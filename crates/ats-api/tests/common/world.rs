//! Generated organizations with random business units, users, roles, and memberships, inserted
//! directly in system scope. Shared by the tenant isolation and permission matrix properties.

use std::collections::{BTreeMap, BTreeSet};

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{
    BusinessUnitId, CandidateId, InvitationId, JobId, JobOpeningId, OrganizationId, UserId,
};
use ats_core::testing;
use proptest::prelude::*;
use sqlx::PgPool;

#[derive(Debug, Clone)]
pub struct UnitSpec {
    pub archived: bool,
    pub external: bool,
}

#[derive(Debug, Clone)]
pub struct UserSpec {
    pub role: OrgRole,
    /// (unit index, role), for members only. Indices wrap around the tenant's units.
    pub memberships: Vec<(usize, BusinessUnitRole)>,
}

#[derive(Debug, Clone)]
pub struct InvitationSpec {
    pub role: OrgRole,
    /// (unit index, role), for member invitations only. Indices wrap around the tenant's units.
    pub memberships: Vec<(usize, BusinessUnitRole)>,
}

#[derive(Debug, Clone)]
pub struct TenantSpec {
    pub units: Vec<UnitSpec>,
    pub users: Vec<UserSpec>,
    /// Pending invitations, sent by the first user.
    pub invitations: Vec<InvitationSpec>,
    /// Whether the first user has an unused password reset token.
    pub reset_token: bool,
    /// Candidates, by unit index (wrapping around the tenant's units), created by the first user.
    pub candidates: Vec<usize>,
    /// Draft jobs with one opening each, by unit index (wrapping around the tenant's units),
    /// created by the first user.
    pub jobs: Vec<usize>,
}

impl TenantSpec {
    /// The unit memberships [`create`] gives the user at index `user`, as (unit index, role):
    /// members only, at most one per unit (the first listed wins), and `client_reviewer` only in
    /// an external-client unit (`interviewer` in any other).
    pub fn memberships(&self, user: usize) -> Vec<(usize, BusinessUnitRole)> {
        let spec = &self.users[user];
        let mut memberships: Vec<(usize, BusinessUnitRole)> = Vec::new();
        if spec.role != OrgRole::Member {
            return memberships;
        }
        for &(index, role) in &spec.memberships {
            let index = index % self.units.len();
            // `client_reviewer` exists only in external-client units.
            let role = if role == BusinessUnitRole::ClientReviewer && !self.units[index].external {
                BusinessUnitRole::Interviewer
            } else {
                role
            };
            if memberships.iter().any(|&(unit, _)| unit == index) {
                continue;
            }
            memberships.push((index, role));
        }
        memberships
    }
}

pub fn org_role() -> impl Strategy<Value = OrgRole> {
    prop::sample::select(OrgRole::ALL.to_vec())
}

pub fn unit_role() -> impl Strategy<Value = BusinessUnitRole> {
    prop::sample::select(BusinessUnitRole::ALL.to_vec())
}

pub fn tenant() -> impl Strategy<Value = TenantSpec> {
    (
        prop::collection::vec((any::<bool>(), any::<bool>()), 1..=3),
        prop::collection::vec(
            (
                org_role(),
                prop::collection::vec((0usize..3, unit_role()), 0..=3),
            ),
            1..=4,
        ),
        prop::collection::vec(
            (
                org_role(),
                prop::collection::vec((0usize..3, unit_role()), 0..=2),
            ),
            0..=2,
        ),
        any::<bool>(),
        prop::collection::vec(0usize..3, 0..=3),
        prop::collection::vec(0usize..3, 0..=2),
    )
        .prop_map(
            |(units, users, invitations, reset_token, candidates, jobs)| TenantSpec {
                units: units
                    .into_iter()
                    .enumerate()
                    // The first unit stays active: an organization always has one.
                    .map(|(i, (archived, external))| UnitSpec {
                        archived: archived && i > 0,
                        external,
                    })
                    .collect(),
                users: users
                    .into_iter()
                    .map(|(role, memberships)| UserSpec { role, memberships })
                    .collect(),
                invitations: invitations
                    .into_iter()
                    .map(|(role, memberships)| InvitationSpec { role, memberships })
                    .collect(),
                reset_token,
                candidates,
                jobs,
            },
        )
}

#[derive(Debug, Clone)]
pub struct Unit {
    pub id: BusinessUnitId,
    pub archived: bool,
    pub external: bool,
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: UserId,
    pub email: String,
    pub role: OrgRole,
    pub memberships: BTreeMap<BusinessUnitId, BusinessUnitRole>,
}

#[derive(Debug, Clone)]
pub struct Invitation {
    pub id: InvitationId,
    /// The link token, as the invited person received it.
    pub token: String,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: CandidateId,
    pub unit: BusinessUnitId,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: JobId,
    pub unit: BusinessUnitId,
    pub opening: JobOpeningId,
}

#[derive(Debug, Clone)]
pub struct Tenant {
    pub id: OrganizationId,
    pub slug: String,
    pub units: Vec<Unit>,
    pub users: Vec<User>,
    pub invitations: Vec<Invitation>,
    pub candidates: Vec<Candidate>,
    pub jobs: Vec<Job>,
    /// An `open` job of the first unit, which the public job pages show.
    pub open_job: Job,
    /// A `pending_approval` job of the first unit, and its pending approval.
    pub pending_job: Job,
    pub pending_approval: ats_core::ids::JobApprovalId,
    pub pipeline: testing::pipeline::PipelineApplicationFixture,
    pub api_key: ats_core::ids::ApiKeyId,
    pub mcp_key: ats_core::ids::ApiKeyId,
    pub gate_proposal: uuid::Uuid,
    /// An interviewer pool of the first unit, with the first user as its member, who also has
    /// scheduling preferences and a calendar connection.
    pub interviewer_pool: uuid::Uuid,
    /// An open scheduling link of the pipeline application, with the pool above.
    pub scheduling_link: uuid::Uuid,
    /// A cancelled interview of that link, with the first user as its interviewer.
    pub scheduled_event: uuid::Uuid,
    pub recorded_interview: uuid::Uuid,
    /// An SMS channel account, whose provider account ID is `AC` and the organization's ID.
    pub account: ats_core::ids::ChannelAccountId,
    pub question_sets: Vec<ats_core::ids::ScreeningQuestionSetId>,
    /// An open email screening session on the pipeline application, with its opening message.
    pub screening_session: uuid::Uuid,
    pub screening_message: uuid::Uuid,
    /// The published career site of the first unit.
    pub career_site_slug: String,
    pub career_site_revision: ats_core::ids::CareerSiteRevisionId,
}

impl Tenant {
    /// Every ID of this organization a response could carry.
    pub fn ids(&self) -> BTreeSet<String> {
        let mut ids = BTreeSet::from([
            self.id.to_string(),
            self.api_key.to_string(),
            self.mcp_key.to_string(),
            self.gate_proposal.to_string(),
            self.interviewer_pool.to_string(),
            self.scheduling_link.to_string(),
            self.scheduled_event.to_string(),
            self.recorded_interview.to_string(),
            self.account.to_string(),
        ]);
        ids.extend(self.question_sets.iter().map(|set| set.to_string()));
        ids.insert(self.screening_session.to_string());
        ids.insert(self.screening_message.to_string());
        ids.extend(self.units.iter().map(|unit| unit.id.to_string()));
        ids.extend(self.users.iter().map(|user| user.id.to_string()));
        ids.extend(self.invitations.iter().map(|i| i.id.to_string()));
        ids.extend(self.candidates.iter().map(|c| c.id.to_string()));
        ids.extend(self.jobs.iter().map(|j| j.id.to_string()));
        ids.extend(self.jobs.iter().map(|j| j.opening.to_string()));
        for job in [&self.open_job, &self.pending_job] {
            ids.insert(job.id.to_string());
            ids.insert(job.opening.to_string());
        }
        ids.insert(self.pending_approval.to_string());
        ids.insert(self.career_site_revision.to_string());
        ids.extend([
            self.pipeline.job_id.to_string(),
            self.pipeline.candidate_id.to_string(),
            self.pipeline.application_id.to_string(),
            self.pipeline.applied_stage_id.to_string(),
            self.pipeline.interview_stage_id.to_string(),
            self.pipeline.transition_id.to_string(),
        ]);
        ids
    }
}

/// Inserts one generated organization.
pub async fn create(pool: &PgPool, spec: &TenantSpec) -> Tenant {
    let slug = format!("w-{}", uuid::Uuid::new_v4().simple());
    let (id, first) = testing::create_organization(pool, &slug).await;
    let mut units = Vec::new();
    for (i, unit) in spec.units.iter().enumerate() {
        let unit_id = if i == 0 {
            first
        } else {
            testing::create_business_unit(pool, id, &format!("unit {i}")).await
        };
        testing::set_business_unit_state(pool, unit_id, unit.archived, unit.external).await;
        units.push(Unit {
            id: unit_id,
            archived: unit.archived,
            external: unit.external,
        });
    }
    let mut users = Vec::new();
    for (index, user) in spec.users.iter().enumerate() {
        let email = format!("{}@example.com", uuid::Uuid::new_v4().simple());
        let user_id = testing::insert_user(pool, id, &email, user.role, None).await;
        let mut memberships = BTreeMap::new();
        for (unit, role) in spec.memberships(index) {
            let unit = &units[unit];
            testing::insert_membership(pool, id, user_id, unit.id, role).await;
            memberships.insert(unit.id, role);
        }
        users.push(User {
            id: user_id,
            email,
            role: user.role,
            memberships,
        });
    }
    let now = super::start_time();
    let mut invitations = Vec::new();
    for spec in &spec.invitations {
        let memberships: Vec<_> = match spec.role {
            OrgRole::Member => spec
                .memberships
                .iter()
                .map(|&(index, role)| {
                    let unit = &units[index % units.len()];
                    let role = if role == BusinessUnitRole::ClientReviewer && !unit.external {
                        BusinessUnitRole::Recruiter
                    } else {
                        role
                    };
                    (unit.id, role)
                })
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
            _ => Vec::new(),
        };
        let email = format!("{}@example.com", uuid::Uuid::new_v4().simple());
        let (invitation_id, token) =
            testing::insert_invitation(pool, id, users[0].id, &email, spec.role, &memberships, now)
                .await;
        invitations.push(Invitation {
            id: invitation_id,
            token: token.expose().to_owned(),
        });
    }
    if spec.reset_token {
        testing::insert_password_reset(pool, id, users[0].id, now).await;
    }
    let mut candidates = Vec::new();
    for (n, &index) in spec.candidates.iter().enumerate() {
        let unit = units[index % units.len()].id;
        let candidate = testing::insert_candidate(
            pool,
            id,
            unit,
            users[0].id,
            &format!("Candidate {n}"),
            &format!("{}@example.com", uuid::Uuid::new_v4().simple()),
            now,
        )
        .await;
        candidates.push(Candidate {
            id: candidate,
            unit,
        });
    }
    let mut jobs = Vec::new();
    for (n, &index) in spec.jobs.iter().enumerate() {
        let unit = units[index % units.len()].id;
        let (job, opening) = ats_core::jobs::testing::insert_job(
            pool,
            id,
            unit,
            users[0].id,
            &format!("Job {n}"),
            now,
        )
        .await;
        jobs.push(Job {
            id: job,
            unit,
            opening,
        });
    }
    // An open job (public) and a pending one (with its approval), both in the first unit.
    let first_unit = units[0].id;
    let (open, open_opening) =
        ats_core::jobs::testing::insert_job(pool, id, first_unit, users[0].id, "Open job", now)
            .await;
    ats_core::jobs::testing::set_job_status(pool, open, ats_core::jobs::JobStatus::Open, now).await;
    let (pending, pending_opening) =
        ats_core::jobs::testing::insert_job(pool, id, first_unit, users[0].id, "Pending job", now)
            .await;
    let pending_approval =
        ats_core::jobs::testing::insert_pending_approval(pool, pending, users[0].id, now).await;
    let pipeline_candidate = testing::insert_candidate(
        pool,
        id,
        first_unit,
        users[0].id,
        "Pipeline candidate",
        "pipeline@example.com",
        now,
    )
    .await;
    let pipeline = testing::pipeline::insert_application(
        pool,
        id,
        first_unit,
        pipeline_candidate,
        users[0].id,
        now,
    )
    .await;
    ats_core::jobs::testing::set_job_status(
        pool,
        JobId::from_uuid(pipeline.job_id),
        ats_core::jobs::JobStatus::Open,
        now,
    )
    .await;
    let mut tx = testing::tenant_tx(pool, id).await;
    let stage = ats_core::ids::PipelineStageId::from_uuid(pipeline.interview_stage_id);
    let application = ats_core::ids::ApplicationId::from_uuid(pipeline.application_id);
    let attribute = uuid::Uuid::new_v4();
    ats_core::scorecards::templates::put(
        &mut tx,
        first_unit,
        JobId::from_uuid(pipeline.job_id),
        stage,
        vec![ats_core::jobs::drafts::AttributeInput {
            id: Some(attribute),
            name: "Communication".into(),
            description: String::new(),
            criterion_id: None,
        }],
        now,
    )
    .await
    .expect("seed scorecard template");
    let panelist = users.iter().find(|user| {
        ats_core::auth::permissions::Permissions::for_user(user.role, &user.memberships).has_in(
            first_unit,
            ats_core::auth::permissions::UnitPermission::InterviewsFeedbackWrite,
        )
    });
    if let Some(panelist) = panelist {
        ats_core::scorecards::panel::set(
            &mut tx,
            first_unit,
            ats_core::scorecards::PanelChange {
                application,
                stage,
                user_ids: vec![panelist.id],
                requested_by: ats_core::repo::candidates::CreatedBy::User(users[0].id),
                at: now,
                trace_id: None,
            },
        )
        .await
        .expect("seed scorecard panel");
        let token = testing::insert_session(pool, id, panelist.id, now).await;
        let (_, staff) = ats_core::auth::sessions::resolve(pool, &token, now)
            .await
            .unwrap()
            .unwrap();
        ats_core::scorecards::submission::submit(
            &mut tx,
            first_unit,
            &staff.unwrap(),
            ats_core::scorecards::Submission {
                application,
                stage,
                ratings: vec![ats_core::scorecards::Rating {
                    attribute_id: attribute,
                    rating: Some(ats_core::scorecards::Recommendation::Yes),
                    note: None,
                }],
                recommendation: ats_core::scorecards::Recommendation::Yes,
                notes: Some(id.to_string()),
                trace_id: None,
                at: now,
            },
        )
        .await
        .expect("seed submitted scorecard");
    }
    let api_key = ats_core::ids::ApiKeyId::new();
    ats_core::repo::api_keys::create(
        &mut tx,
        &ats_core::repo::api_keys::NewApiKey {
            id: api_key,
            token: &ats_core::auth::api_keys::ApiKeyToken::generate(),
            name: "Isolation fixture",
            grant: ats_core::auth::permissions::ApiKeyGrant::OrganizationAdmin,
            created_by: users[0].id,
            now,
            expires_at: None,
        },
    )
    .await
    .expect("seed API key");
    let mcp_key = ats_core::ids::ApiKeyId::new();
    ats_core::repo::mcp_keys::create(
        &mut tx,
        mcp_key,
        &ats_core::auth::api_keys::ApiKeyToken::generate(),
        "Isolation fixture",
        users[0].id,
        now,
        now + jiff::SignedDuration::from_hours(24),
    )
    .await
    .expect("seed MCP key");
    let account = ats_core::ids::ChannelAccountId::new();
    ats_core::repo::messaging_accounts::insert(
        &mut tx,
        &ats_core::repo::messaging_accounts::NewStoredAccount {
            id: account,
            kind: ats_core::messaging::ChannelKind::Sms,
            display_name: format!("Account of {slug}"),
            sender_id: "+15551230000".to_owned(),
            provider_account_id: format!("AC{}", id.as_uuid().simple()),
            access_secret: vec![7; 40],
            webhook_secret: None,
            webhook_secret_digest: None,
            verify_token: None,
            templates: ats_core::messaging::accounts::Templates::default(),
        },
        now,
    )
    .await
    .expect("seed messaging account");
    let mut question_sets = Vec::new();
    for (unit, job) in jobs
        .iter()
        .map(|j| (j.unit, j.id))
        .chain([(first_unit, open), (first_unit, pending)])
    {
        use ats_core::messaging::screening::{self, CriterionInput, QuestionInput};
        let questions = screening::validate(vec![QuestionInput {
            text: format!("Why join {slug}?"),
            criteria: vec![CriterionInput {
                id: None,
                text: "Gives a reason".to_owned(),
            }],
            ..Default::default()
        }])
        .expect("valid fixture");
        let set =
            ats_core::repo::screening_question_sets::save(&mut tx, unit, job, &questions, now)
                .await
                .expect("seed screening questions")
                .expect("stored fixture");
        question_sets.push(set.id);
    }
    tx.commit()
        .await
        .expect("commit API key and screening fixtures");
    // Only its ID matters to the isolation requests: a pending proposal of the first user.
    let gate_proposal = uuid::Uuid::new_v4();
    let mut system = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *system)
        .await
        .expect("system access");
    sqlx::query(
        "INSERT INTO mcp_gate_proposals (id, organization_id, business_unit_id, user_id,
             gate, subject_id, binding, decision, status, created_at, expires_at)
         VALUES ($1, $2, $3, $4, 'job_approval', $5,
             jsonb_build_object('approval_id', $6::uuid), 'approve', 'pending',
             to_timestamp($7::float8), to_timestamp($7::float8) + interval '1 hour')",
    )
    .bind(gate_proposal)
    .bind(id.as_uuid())
    .bind(units[0].id.as_uuid())
    .bind(users[0].id.as_uuid())
    .bind(pending.as_uuid())
    .bind(pending_approval.as_uuid())
    .bind(now.as_second())
    .execute(&mut *system)
    .await
    .expect("seed gate proposal");
    system.commit().await.expect("commit the proposal");
    let interviewer_pool = scheduling(pool, id, first_unit, users[0].id).await;
    let scheduling_link = scheduling_link(
        pool,
        id,
        first_unit,
        &pipeline,
        interviewer_pool,
        users[0].id,
    )
    .await;
    let scheduled_event = scheduled_event(pool, scheduling_link, users[0].id).await;
    let (screening_session, screening_message) =
        screening_session(pool, id, first_unit, &pipeline, users[0].id).await;
    let (career_site_slug, career_site_revision) =
        published_career_site(pool, id, first_unit, users[0].id).await;
    Tenant {
        id,
        slug,
        units,
        users,
        invitations,
        candidates,
        jobs,
        open_job: Job {
            id: open,
            unit: first_unit,
            opening: open_opening,
        },
        pending_job: Job {
            id: pending,
            unit: first_unit,
            opening: pending_opening,
        },
        pending_approval,
        pipeline,
        api_key,
        mcp_key,
        gate_proposal,
        interviewer_pool,
        scheduling_link,
        scheduled_event,
        recorded_interview: uuid::Uuid::new_v4(),
        account,
        question_sets,
        screening_session,
        screening_message,
        career_site_slug,
        career_site_revision,
    }
}

/// A published site of `unit`, under a slug no other organization uses.
/// Stores the rows directly: a start needs a channel adapter, and this fixture must not depend
/// on the operation the isolation property tests.
pub async fn screening_session(
    pool: &PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    pipeline: &testing::pipeline::PipelineApplicationFixture,
    started_by: UserId,
) -> (uuid::Uuid, uuid::Uuid) {
    let (session, message) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(organization.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO messaging_sessions
             (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
              channel, locale, status, ai_review, questions_snapshot, notice_snapshot,
              started_by, started_at)
         VALUES ($1, $2, $3, $4, $5, $6, 'email', 'en-US', 'initiated', 'pending', '[]', '[]',
             jsonb_build_object('kind', 'user', 'id', $7::uuid), now())",
    )
    .bind(session)
    .bind(organization.as_uuid())
    .bind(unit.as_uuid())
    .bind(pipeline.job_id)
    .bind(pipeline.application_id)
    .bind(pipeline.candidate_id.as_uuid())
    .bind(started_by.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("seed screening session");
    sqlx::query(
        "INSERT INTO messaging_messages
             (id, organization_id, business_unit_id, session_id, candidate_id, channel,
              direction, role, turn, content_kind, body, delivery_status, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, 'email', 'outbound', 'opening', 0, 'text', $6, 'sent',
             now(), now())",
    )
    .bind(message)
    .bind(organization.as_uuid())
    .bind(unit.as_uuid())
    .bind(session)
    .bind(pipeline.candidate_id.as_uuid())
    .bind(organization.as_uuid().to_string())
    .execute(&mut *tx)
    .await
    .expect("seed screening message");
    tx.commit().await.unwrap();
    (session, message)
}

async fn published_career_site(
    pool: &PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    author: UserId,
) -> (String, ats_core::ids::CareerSiteRevisionId) {
    use ats_core::career_site::publish::{Publish, PublishOutcome, publish};
    use ats_core::career_site::revisions::{self, NewDraft};
    use ats_core::privacy::audit::Actor;

    let slug = format!("s-{}", uuid::Uuid::new_v4().simple());
    let mut document: serde_json::Value = serde_json::from_str(include_str!(
        "../../../ats-core/src/career_site/fixtures/generate.en-US.json"
    ))
    .expect("the fixture is JSON");
    document["theme"]["logo_url"] = serde_json::Value::Null;
    let mut tx = testing::tenant_tx(pool, organization).await;
    ats_core::repo::business_units::set_career_site_slug(&mut tx, unit, &slug)
        .await
        .expect("seed the slug");
    let revision = revisions::insert(
        &mut tx,
        NewDraft {
            unit,
            parent_revision_id: None,
            language: ats_core::jobs::JobLanguage::EnUs,
            document: serde_json::from_value(document).expect("a document"),
            prompt: None,
            author,
            actor: Actor::User(author),
            trace_id: None,
            at: super::start_time(),
        },
    )
    .await
    .expect("seed a revision");
    let outcome = publish(
        &mut tx,
        Publish {
            unit,
            target: revision.id,
            expected: None,
            actor: Actor::User(author),
            trace_id: None,
            at: super::start_time(),
        },
    )
    .await
    .expect("publish the seed");
    assert!(matches!(outcome, PublishOutcome::Published(_)));
    tx.commit().await.expect("commit the site");
    (slug, revision.id)
}

async fn scheduling_link(
    pool: &sqlx::PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    pipeline: &testing::pipeline::PipelineApplicationFixture,
    interviewer_pool: uuid::Uuid,
    user: UserId,
) -> uuid::Uuid {
    let link = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query(
        "INSERT INTO scheduling_links (id, organization_id, business_unit_id, job_id,
             application_id, candidate_id, stage_id, pool_id, title, duration_minutes, status,
             expires_at, invitation_channel, invitation_delivery, created_by, created_at,
             updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'Interview', 30, 'open',
             now() + interval '7 days', 'none', 'no_channel',
             jsonb_build_object('kind', 'user', 'id', $9::uuid), now(), now())",
    )
    .bind(link)
    .bind(organization.as_uuid())
    .bind(unit.as_uuid())
    .bind(pipeline.job_id)
    .bind(pipeline.application_id)
    .bind(pipeline.candidate_id.as_uuid())
    .bind(pipeline.applied_stage_id)
    .bind(interviewer_pool)
    .bind(user.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("seed scheduling link");
    tx.commit().await.expect("commit the link");
    link
}

/// Cancelled, so that a cancel of it is refused and queues nothing.
async fn scheduled_event(pool: &sqlx::PgPool, link: uuid::Uuid, user: UserId) -> uuid::Uuid {
    let event = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query(
        "INSERT INTO scheduled_events (id, organization_id, business_unit_id, job_id,
             application_id, link_id, candidate_id, interviewer_user_id, provider,
             provider_account_id, starts_at, ends_at, blocked_range, interviewer_time_zone,
             candidate_time_zone, status, cancel_reason, cancelled_at, calendar_sync,
             sync_operation, reminder_channel, confirmation_delivery, booked_at)
         SELECT $1, organization_id, business_unit_id, job_id, application_id, id, candidate_id,
             $2, 'google', 'account', t, t + interval '30 minutes',
             tstzrange(t, t + interval '30 minutes'), 'Etc/UTC', 'Etc/UTC', 'cancelled', 'staff',
             now(), 'synced', 'delete', 'none', 'skipped', now()
         FROM scheduling_links,
             LATERAL (SELECT date_bin('15 minutes', now() + interval '2 days',
                 timestamptz '2000-01-01 00:00:00+00') AS t) AS slot
         WHERE id = $3",
    )
    .bind(event)
    .bind(user.as_uuid())
    .bind(link)
    .execute(&mut *tx)
    .await
    .expect("seed scheduled event");
    tx.commit().await.expect("commit the event");
    event
}

/// Preferences and a calendar connection of `user`, and a pool of `unit` with that member.
async fn scheduling(
    pool: &sqlx::PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
) -> uuid::Uuid {
    let pool_id = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    for statement in [
        "INSERT INTO scheduling_preferences (organization_id, user_id, time_zone, weekly_hours,
             revision, updated_at)
         VALUES ($1, $2, 'Etc/UTC', '{\"mon\":[{\"start\":\"09:00\",\"end\":\"17:00\"}]}', 1,
             timestamptz '2026-01-01 00:00:00+00')",
        "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
             provider_account_id, refresh_token, granted_scopes, status, revision, token_version,
             created_at, updated_at)
         VALUES (gen_random_uuid(), $1, $2, 'google', 'account-' || $1::text, '\\x00', '{}',
             'active', 1, 1, timestamptz '2026-01-01 00:00:00+00',
             timestamptz '2026-01-01 00:00:00+00')",
    ] {
        sqlx::query(statement)
            .bind(organization.as_uuid())
            .bind(user.as_uuid())
            .execute(&mut *tx)
            .await
            .expect("seed scheduling");
    }
    sqlx::query(
        "INSERT INTO interviewer_pools (id, organization_id, business_unit_id, name, allocation,
             created_by, created_at, updated_at)
         VALUES ($1, $2, $3, 'Panel', 'round_robin',
             jsonb_build_object('kind', 'user', 'id', $4::uuid),
             timestamptz '2026-01-01 00:00:00+00', timestamptz '2026-01-01 00:00:00+00')",
    )
    .bind(pool_id)
    .bind(organization.as_uuid())
    .bind(unit.as_uuid())
    .bind(user.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("seed pool");
    sqlx::query(
        "INSERT INTO interviewer_pool_members (organization_id, business_unit_id, pool_id,
             user_id, position)
         VALUES ($1, $2, $3, $4, 0)",
    )
    .bind(organization.as_uuid())
    .bind(unit.as_uuid())
    .bind(pool_id)
    .bind(user.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("seed pool member");
    tx.commit().await.expect("commit scheduling");
    pool_id
}
