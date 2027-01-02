//! Production startup and assessment work under the restricted serving login.

mod common;

use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::assessments::{credential::AssessmentLinkKey, runner::at_test_time};
use ats_core::auth::OrgRole;
use ats_core::config::DatabaseSettings;
use ats_core::ids::OrganizationId;
use ats_core::queue::{
    OrdinaryQueue, PROTECTED_QUEUE_SQL, ProtectedAssessmentQueue, ProtectedQueueRuntime,
    RunOutcome, run_assessment,
};
use ats_core::testing::{self, protected_queue::*};
use ats_workers::assessments::{Mail, ProtectedHandler};
use common::roles::{apply_grants, documented_sql};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

async fn installation() -> Provisioned {
    let (old, upgrade) = PROTECTED_QUEUE_SQL
        .split_once("-- Assessment queue upgrade")
        .unwrap();
    let p = provision_with(old).await;
    let mut owner = p.owner.acquire().await.unwrap();
    let role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&mut *owner)
        .await
        .unwrap();
    let grants = documented_sql("ON ALL TABLES IN SCHEMA public TO");
    apply_grants(&mut owner, &grants, &role, &p.login.name).await;
    sqlx::raw_sql(upgrade).execute(&mut *owner).await.unwrap();
    drop(owner);
    let runtime = assessment_runtime(&p).await;
    assert!(runtime.register_assessments().await.is_err());
    enable_assessments(&p).await;
    p
}

fn protected_config(p: &Provisioned) -> ApiConfig {
    let mut config = config(p);
    config.protected_queue = Some(ats_api::app::ProtectedQueueSettings {
        installation: p.installation,
        generation: p.generation,
        key: ats_core::secret::Secret::new(p.key),
    });
    config
}

fn config(p: &Provisioned) -> ApiConfig {
    let mut config = ApiConfig::from_lookup(|name| match name {
        "IDENTITY_DIGEST_KEY" => Some(testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(testing::TEST_OFFER_LINK_KEY.to_owned()),
        "SPAM_NETWORK_KEY" => Some(testing::TEST_SPAM_NETWORK_KEY.to_owned()),
        "SCHEDULING_LINK_KEY" => Some(testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => Some(testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned()),
        "DATABASE_URL" => Some(p.database.url()),
        "VEYTOR_MIGRATE_ON_START" => Some("false".to_owned()),
        "PUBLIC_ORIGIN" => Some(common::ORIGIN.to_owned()),
        _ => None,
    })
    .unwrap();
    config.database = DatabaseSettings::new(
        p.database
            .connect_options()
            .username(&p.login.name)
            .password(&p.login.password),
    );
    config
}

#[tokio::test]
async fn a_protected_installation_refuses_ordinary_startup_even_without_a_signing_key() {
    let p = installation().await;
    let mut login = p.login.connect(&p.database).await;
    assert!(
        sqlx::query("SELECT * FROM underway.task")
            .execute(&mut login)
            .await
            .is_err()
    );
    assert!(PreparedApi::prepare(&config(&p)).await.is_err());
}

#[tokio::test]
async fn protected_startup_checks_the_installation_and_live_approval_before_registration() {
    let p = installation().await;
    let mut config = protected_config(&p);
    config.protected_queue.as_mut().unwrap().installation = Uuid::new_v4();
    assert!(PreparedApi::prepare(&config).await.is_err());
    config.protected_queue.as_mut().unwrap().installation = p.installation;
    let mut authority = p.authority.connect().await;
    sqlx::query("SELECT queue_approval.withdraw($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&mut authority)
        .await
        .unwrap();
    assert!(PreparedApi::prepare(&config).await.is_err());
    let registered: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task_queue WHERE name LIKE 'assessments.%'",
    )
    .fetch_one(&p.owner)
    .await
    .unwrap();
    assert_eq!(registered, 0);
    publish_and_reopen(&p, 3).await;
    let prepared = PreparedApi::prepare(&config).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let org = OrganizationId::from_uuid(p.org);
    let actor =
        testing::insert_user(&p.owner, org, "staff@example.test", OrgRole::Owner, None).await;
    let session = testing::insert_session(&p.owner, org, actor, jiff::Timestamp::now()).await;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let mut server = tokio::spawn(prepared.serve(listener, async move {
        let _ = stopped.await;
    }));
    tokio::select! {
        result = &mut server => panic!("protected startup failed: {result:?}"),
        () = async {
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                loop {
                    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name='assessments.overdue' AND state='succeeded'")
                        .fetch_one(&p.owner).await.unwrap();
                    if count == 1 { break; }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
        } => {}
    }
    let at = jiff::Timestamp::now();
    let candidate = testing::insert_candidate(
        &p.owner,
        org,
        p.unit,
        actor,
        "Candidate",
        "reader@example.test",
        at,
    )
    .await;
    let application =
        testing::pipeline::insert_application(&p.owner, org, p.unit, candidate, actor, at).await;
    let response = reqwest::Client::new()
        .get(format!(
            "http://{address}/v1/business-units/{}/applications/{}/assessments",
            p.unit, application.application_id
        ))
        .header(
            "cookie",
            format!("__Host-veytor_session={}", session.cookie_value()),
        )
        .header("origin", common::ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    let registered: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task_queue WHERE name LIKE 'assessments.%'",
    )
    .fetch_one(&p.owner)
    .await
    .unwrap();
    assert_eq!(registered, 4);
}

struct Journey {
    p: Provisioned,
    config: ApiConfig,
    pool: sqlx::PgPool,
    runtime: ProtectedQueueRuntime,
    session: String,
    prefix: String,
    paths: Vec<String>,
    template: Value,
}

impl Journey {
    // Keep startup futures off the test thread stack as serving dependencies grow.
    async fn new() -> Self {
        let p = installation().await;
        let mut config = protected_config(&p);
        config.assessment_link_key =
            Some(AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap());
        let pool = ats_core::db::connect(&config.database).await.unwrap();
        let runtime = ProtectedQueueRuntime::connect(pool.clone(), p.installation)
            .await
            .unwrap();
        runtime.register_assessments().await.unwrap();
        let org = OrganizationId::from_uuid(p.org);
        let unit = p.unit;
        let actor =
            testing::insert_user(&p.owner, org, "owner@example.test", OrgRole::Owner, None).await;
        let session = testing::insert_session(&p.owner, org, actor, jiff::Timestamp::now())
            .await
            .cookie_value()
            .to_owned();
        let prefix = format!("/v1/business-units/{unit}");
        let mut paths = Vec::new();
        for i in 0..3 {
            let at = jiff::Timestamp::now();
            let candidate = testing::insert_candidate(
                &p.owner,
                org,
                unit,
                actor,
                "Candidate",
                &format!("person-{i}@example.test"),
                at,
            )
            .await;
            let application =
                testing::pipeline::insert_application(&p.owner, org, unit, candidate, actor, at)
                    .await;
            paths.push(format!(
                "/applications/{}/assessments",
                application.application_id
            ));
        }
        let mut journey = Self {
            p,
            config,
            pool,
            runtime,
            session,
            prefix,
            paths,
            template: Value::Null,
        };
        let router = Box::pin(PreparedApi::prepare(&journey.config))
            .await
            .unwrap()
            .router();
        let template = journey
            .staff(
                &router,
                "POST",
                "/assessment-templates",
                Some(
                    &json!({"kind":"questionnaire","title":"Sample","time_limit_minutes":20,
                    "questions":[{"type":"single_choice","prompt":"Choose one","points":10,
                        "options":[{"label":"First","correct":true},{"label":"Second"}]}]}),
                ),
                201,
            )
            .await;
        journey.template = json!({"template_id":template["id"]});
        journey
    }

    async fn transaction(&self) -> sqlx::Transaction<'_, sqlx::Postgres> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id',$1,true)")
            .bind(self.p.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    async fn staff(
        &self,
        router: &axum::Router,
        method: &str,
        path: &str,
        body: Option<&Value>,
        expected: u16,
    ) -> Value {
        let request = common::session_request(
            method,
            &format!("{}{path}", self.prefix),
            Some(&self.session),
            body,
        );
        let response = common::send(router, request).await;
        assert_eq!(response.status, expected, "{path}: {}", response.text);
        response.json()
    }

    async fn send(&self, router: &axum::Router, index: usize) -> Uuid {
        let sent = self
            .staff(
                router,
                "POST",
                &self.paths[index],
                Some(&self.template),
                201,
            )
            .await;
        sent["id"].as_str().unwrap().parse().unwrap()
    }

    async fn runner(
        &self,
        router: &axum::Router,
        id: Uuid,
        suffix: &str,
        body: Option<&Value>,
    ) -> Value {
        let token = self
            .config
            .assessment_link_key
            .as_ref()
            .unwrap()
            .issue(id, 1);
        let mut request = common::session_request(
            if suffix.starts_with("/answers/") {
                "PUT"
            } else if body.is_some() {
                "POST"
            } else {
                "GET"
            },
            &format!("/v1/assessments/current{suffix}"),
            None,
            body,
        );
        request.headers_mut().insert(
            "authorization",
            format!("Assessment {token}").parse().unwrap(),
        );
        let response = common::send(router, request).await;
        assert_eq!(response.status, 200, "runner {suffix}");
        assert_eq!(response.headers["cache-control"], "private, no-store");
        response.json()
    }

    async fn start(&self, router: &axum::Router, id: Uuid) {
        let current = self.runner(router, id, "", None).await;
        let notice = json!({"notice_version":current["notice"]["version"], "notice_sha256":current["notice"]["sha256"]});
        let started = self.runner(router, id, "/start", Some(&notice)).await;
        let item = &started["items"][0];
        let answer = json!({"revision":1, "option_id": item["options"][0]["id"]});
        let path = format!("/answers/{}", item["id"].as_str().unwrap());
        self.runner(router, id, &path, Some(&answer)).await;
    }

    fn handler(&self, mail: Option<Mail>) -> ProtectedHandler {
        let producer =
            ProtectedAssessmentQueue::new(self.p.installation, self.p.generation, self.p.key);
        ProtectedHandler::new(
            self.pool.clone(),
            Arc::new(producer),
            mail,
            None,
            Duration::from_millis(100),
        )
    }

    async fn run(&self, queue: OrdinaryQueue, handler: &ProtectedHandler) -> RunOutcome {
        let org = match queue {
            OrdinaryQueue::AssessmentInvitation | OrdinaryQueue::AssessmentFinalize => {
                Some(self.p.org)
            }
            _ => None,
        };
        run_assessment(&self.runtime, queue, org, handler)
            .await
            .unwrap()
    }

    async fn tick(&self, queue: OrdinaryQueue, handler: &ProtectedHandler) {
        assert!(self.runtime.schedule_assessment(queue).await.unwrap());
        assert_eq!(self.run(queue, handler).await, RunOutcome::Completed);
    }
}

#[tokio::test]
async fn protected_key_off_restart_preserves_pending_work_and_allows_staff_actions() {
    use ats_core::assessments::delivery::Route;
    use ats_core::email::{EmailBackend, EmailSettings, Mailbox};
    use ats_core::queue::{AssessmentHandler, AssessmentWork};
    let j = Box::pin(Journey::new()).await;
    let router = Box::pin(PreparedApi::prepare(&j.config))
        .await
        .unwrap()
        .router();
    let started = j.send(&router, 0).await;
    j.start(&router, started).await;
    let final_id = j.send(&router, 1).await;
    j.start(&router, final_id).await;
    j.runner(&router, final_id, "/submit", Some(&json!({})))
        .await;
    let pending = j.send(&router, 2).await;
    drop(router);

    let mut off = j.config.clone();
    off.assessment_link_key = None;
    let router = Box::pin(PreparedApi::prepare(&off)).await.unwrap().router();
    j.staff(
        &router,
        "GET",
        &format!("/assessment-submissions/{started}"),
        None,
        200,
    )
    .await;
    j.staff(
        &router,
        "POST",
        &format!("/assessment-submissions/{started}/cancel"),
        None,
        200,
    )
    .await;
    j.staff(
        &router,
        "POST",
        &format!("/assessment-submissions/{final_id}/void"),
        Some(&json!({"reason":"sent_in_error"})),
        200,
    )
    .await;
    let parked = j.handler(None);
    j.tick(OrdinaryQueue::AssessmentOverdue, &parked).await;
    for _ in 0..3 {
        assert_eq!(
            j.run(OrdinaryQueue::AssessmentInvitation, &parked).await,
            RunOutcome::Deferred
        );
    }
    let mut tx = j.transaction().await;
    let state: (String, i32) = sqlx::query_as("SELECT invitation_email, attempts FROM assessment_submissions WHERE organization_id=$1 AND id=$2")
        .bind(j.p.org).bind(pending).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(state, ("pending".to_owned(), 0));
    sqlx::query("UPDATE assessment_submissions SET updated_at=clock_timestamp()-interval '16 minutes' WHERE organization_id=$1 AND id=$2")
        .bind(j.p.org).bind(pending).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let issuance = json!({"organization_id":j.p.org,"submission_id":pending,"signing_generation":1,"link_version":1});
    let cancelled: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task t WHERE t.canonical_organization_id=$1 AND t.canonical_input=$2 AND t.state='cancelled' AND NOT EXISTS (SELECT 1 FROM underway.task_attempt a WHERE a.task_queue_name=t.task_queue_name AND a.task_id=t.id)")
        .bind(j.p.org).bind(&issuance).fetch_one(&j.p.owner).await.unwrap();
    assert_eq!(cancelled, 1);

    let mailpit = testing::mailpit::Mailpit::from_env();
    let settings = EmailSettings {
        from: Mailbox::with_name("sender@example.test", "Private organization").unwrap(),
        backend: EmailBackend::Smtp(mailpit.smtp_settings()),
    };
    let active = j.handler(Some(Mail {
        key: j.config.assessment_link_key.clone().unwrap(),
        origin: common::ORIGIN.to_owned(),
        route: Route::new("local-mailpit", &settings).unwrap(),
    }));
    j.tick(OrdinaryQueue::AssessmentSweep, &active).await;
    assert_eq!(active.handle(AssessmentWork::Sweep).await, Ok(true));
    let other = Uuid::new_v4();
    let forbidden = run_assessment(
        &j.runtime,
        OrdinaryQueue::AssessmentInvitation,
        Some(other),
        &active,
    )
    .await;
    assert!(forbidden.is_err());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE canonical_organization_id=$1 AND canonical_input=$2 AND state='pending'")
        .bind(j.p.org).bind(&issuance).fetch_one(&j.p.owner).await.unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        j.run(OrdinaryQueue::AssessmentInvitation, &active).await,
        RunOutcome::Completed
    );
    let mut tx = j.transaction().await;
    let state: (String, i32) = sqlx::query_as("SELECT invitation_email, attempts FROM assessment_submissions WHERE organization_id=$1 AND id=$2")
        .bind(j.p.org).bind(pending).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(state, ("sent".to_owned(), 1));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn protected_finalization_replaces_blocked_work_but_retains_a_failed_lease() {
    let j = Box::pin(Journey::new()).await;
    let router = Box::pin(PreparedApi::prepare(&j.config))
        .await
        .unwrap()
        .router();
    let handler = j.handler(None);
    for row_locked in [false, true] {
        let id = j.send(&router, usize::from(row_locked)).await;
        let past = jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - 3600).unwrap();
        at_test_time(past, j.start(&router, id)).await;
        let mut held = j.transaction().await;
        if row_locked {
            sqlx::query("SELECT id FROM assessment_submissions WHERE organization_id=$1 AND id=$2 FOR UPDATE")
                .bind(j.p.org).bind(id).execute(&mut *held).await.unwrap();
        } else {
            sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended('assessments.cutoff:' || $1::text, 0))")
                .bind(id).execute(&mut *held).await.unwrap();
        }
        let before: i64 =
            sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp())*1000000)::bigint")
                .fetch_one(&j.pool)
                .await
                .unwrap();
        let outcome = j.run(OrdinaryQueue::AssessmentFinalize, &handler).await;
        assert_eq!(
            outcome,
            if row_locked {
                RunOutcome::Failed
            } else {
                RunOutcome::Completed
            }
        );
        let tasks: Vec<(String,bool)> = sqlx::query_as("SELECT state::text, extract(epoch FROM created_at+delay)*1000000 >= $3::bigint+1000000 FROM underway.task WHERE canonical_organization_id=$1 AND canonical_input->>'submission_id'=$2 AND task_queue_name='assessments.finalize' ORDER BY created_at")
            .bind(j.p.org).bind(id.to_string()).bind(before).fetch_all(&j.p.owner).await.unwrap();
        if row_locked {
            assert_eq!(tasks, [("pending".to_owned(), true)]);
        } else {
            assert_eq!(
                tasks,
                [
                    ("succeeded".to_owned(), false),
                    ("pending".to_owned(), true)
                ]
            );
        }
        held.commit().await.unwrap();
        tokio::time::timeout(Duration::from_secs(40), async {
            loop {
                match j.run(OrdinaryQueue::AssessmentFinalize, &handler).await {
                    RunOutcome::Completed => break,
                    RunOutcome::Idle => tokio::task::yield_now().await,
                    outcome => panic!("unexpected finalization outcome {outcome:?}"),
                }
            }
        })
        .await
        .unwrap();
        let detail = j
            .staff(
                &router,
                "GET",
                &format!("/assessment-submissions/{id}"),
                None,
                200,
            )
            .await;
        assert_eq!(detail["status"], "timed_out");
        let mut tx = j.transaction().await;
        let score: i32 = sqlx::query_scalar(
            "SELECT earned_points FROM assessment_submissions WHERE organization_id=$1 AND id=$2",
        )
        .bind(j.p.org)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(score, 10);
        tx.commit().await.unwrap();
        let mut tx = j.transaction().await;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_logs WHERE organization_id=$1 AND to_jsonb(audit_logs)::text LIKE '%assessment.finalized%' AND to_jsonb(audit_logs)::text LIKE '%' || $2::text || '%'")
            .bind(j.p.org).bind(id).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(count, 1);
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn protected_early_wake_preserves_the_original_cutoff_and_a_submit_wins_once() {
    let j = Box::pin(Journey::new()).await;
    let router = Box::pin(PreparedApi::prepare(&j.config))
        .await
        .unwrap()
        .router();
    let id = j.send(&router, 0).await;
    let past = jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - 3600).unwrap();
    at_test_time(past, j.start(&router, id)).await;
    let handler = j.handler(None);
    let early = at_test_time(past, j.run(OrdinaryQueue::AssessmentFinalize, &handler)).await;
    assert_eq!(early, RunOutcome::Completed);
    let mut tx = j.transaction().await;
    let cutoff: i64 = sqlx::query_scalar("SELECT (extract(epoch FROM deadline_at+interval '30 seconds')*1000000)::bigint FROM assessment_submissions WHERE organization_id=$1 AND id=$2")
        .bind(j.p.org).bind(id).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let replacement: i64 = sqlx::query_scalar("SELECT (extract(epoch FROM created_at+delay)*1000000)::bigint FROM underway.task WHERE canonical_organization_id=$1 AND canonical_input->>'submission_id'=$2 AND task_queue_name='assessments.finalize' AND state='pending'")
        .bind(j.p.org).bind(id.to_string()).fetch_one(&j.p.owner).await.unwrap();
    assert!(replacement >= cutoff + 1_000_000);
    let submitted = at_test_time(past, j.runner(&router, id, "/submit", Some(&json!({})))).await;
    assert_eq!(submitted["status"], "submitted");
    assert!(submitted.get("items").is_none() && submitted.get("answers").is_none());
    let mut tx = j.transaction().await;
    let (score, count): (i32,i64) = sqlx::query_as("SELECT s.earned_points, (SELECT count(*) FROM audit_logs WHERE organization_id=$1 AND to_jsonb(audit_logs)::text LIKE '%assessment.finalized%' AND to_jsonb(audit_logs)::text LIKE '%' || $2::text || '%') FROM assessment_submissions s WHERE s.organization_id=$1 AND s.id=$2")
        .bind(j.p.org).bind(id).fetch_one(&mut *tx).await.unwrap();
    assert_eq!((score, count), (10, 1));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn protected_startup_advances_due_assessments_through_finalizer_and_lost_job_sweep() {
    for lost in [false, true] {
        Box::pin(check_protected_deadline(lost)).await;
    }
}

async fn check_protected_deadline(lost: bool) {
    let j = Box::pin(Journey::new()).await;
    if !lost {
        // Consume this sweep window before the attempt exists so only the scheduled job can win.
        j.tick(OrdinaryQueue::AssessmentSweep, &j.handler(None))
            .await;
    }
    let prepared = Box::pin(PreparedApi::prepare(&j.config)).await.unwrap();
    let router = prepared.router();
    let mut tx = j.transaction().await;
    sqlx::query("UPDATE jobs SET status='open', opened_at=now(), approved_title=title WHERE organization_id=$1 AND business_unit_id=$2")
        .bind(j.p.org).bind(j.p.unit.as_uuid()).execute(&mut *tx).await.unwrap();
    let stages: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT a.id,a.job_id,s.id FROM applications a JOIN pipeline_stages s
         ON s.organization_id=a.organization_id AND s.business_unit_id=a.business_unit_id AND s.job_id=a.job_id
         WHERE a.organization_id=$1 AND a.business_unit_id=$2 AND s.default_key='interview'"
    ).bind(j.p.org).bind(j.p.unit.as_uuid()).fetch_all(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let path = &j.paths[0];
    let (application, job, target) = stages
        .iter()
        .find(|(id, _, _)| path.contains(&id.to_string()))
        .copied()
        .unwrap();
    let next = j
        .staff(
            &router,
            "POST",
            "/assessment-templates",
            Some(&json!({"kind":"disc","title":"Interview profile"})),
            201,
        )
        .await;
    j.staff(
        &router,
        "PATCH",
        &format!("/jobs/{job}/stages/{target}"),
        Some(&json!({
            "entry_automations":[{"type":"send_assessment","template_id":next["id"]}]
        })),
        200,
    )
    .await;
    let mut settings = j.template.clone();
    settings["passing_score"] = json!(70);
    settings["advance_to_stage_id"] = json!(target);
    let sent = j.staff(&router, "POST", path, Some(&settings), 201).await;
    let id: Uuid = serde_json::from_value(sent["id"].clone()).unwrap();
    let past = jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - 3600).unwrap();
    at_test_time(past, j.start(&router, id)).await;
    if lost {
        // Remove only this submission's finalizer before the serving workers start.
        let removed = sqlx::query(
            "DELETE FROM underway.task WHERE task_queue_name='assessments.finalize'
                AND canonical_organization_id=$1 AND canonical_input->>'submission_id'=$2",
        )
        .bind(j.p.org)
        .bind(id.to_string())
        .execute(&j.p.owner)
        .await
        .unwrap();
        assert_eq!(removed.rows_affected(), 1);
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(prepared.serve(listener, async move {
        let _ = stopped.await;
    }));
    let completed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let mut tx = j.transaction().await;
            let transition: Option<Uuid> = sqlx::query_scalar(
                "SELECT s.progression_transition_id FROM assessment_submissions s
                 JOIN stage_automation_runs r ON r.organization_id=s.organization_id
                    AND r.business_unit_id=s.business_unit_id AND r.application_id=s.application_id
                    AND r.transition_id=s.progression_transition_id
                 WHERE s.organization_id=$1 AND s.business_unit_id=$2 AND s.id=$3
                   AND s.progression='advanced' AND r.status='sent' AND r.completed_at IS NOT NULL"
            ).bind(j.p.org).bind(j.p.unit.as_uuid()).bind(id).fetch_optional(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
            if let Some(transition) = transition {
                let acknowledged: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM underway.task WHERE task_queue_name='pipeline.stage_entry'
                       AND canonical_organization_id=$1 AND canonical_input->>'transition_id'=$2 AND state='succeeded')
                     AND ($4 OR EXISTS (SELECT 1 FROM underway.task WHERE task_queue_name='assessments.finalize'
                       AND canonical_organization_id=$1 AND canonical_input->>'submission_id'=$3 AND state='succeeded'))"
                ).bind(j.p.org).bind(transition.to_string()).bind(id.to_string()).bind(lost)
                .fetch_one(&j.p.owner).await.unwrap();
                if acknowledged { break; }
            }
            tokio::task::yield_now().await;
        }
    }).await;
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    completed.expect("the protected deadline and stage workers must acknowledge the move");

    let mut tx = j.transaction().await;
    let result: (String, bool, Uuid, Uuid, i64, i64) = sqlx::query_as(
            "SELECT s.status,s.passed,a.current_stage_id,s.progression_transition_id,
                (SELECT count(*) FROM stage_transitions t WHERE t.organization_id=s.organization_id
                 AND t.business_unit_id=s.business_unit_id AND t.application_id=s.application_id),
                (SELECT count(*) FROM stage_automation_runs r WHERE r.organization_id=s.organization_id
                 AND r.business_unit_id=s.business_unit_id AND r.application_id=s.application_id
                 AND r.transition_id=s.progression_transition_id)
             FROM assessment_submissions s JOIN applications a ON a.organization_id=s.organization_id
              AND a.business_unit_id=s.business_unit_id AND a.id=s.application_id
             WHERE s.organization_id=$1 AND s.business_unit_id=$2 AND s.id=$3 AND a.id=$4"
        ).bind(j.p.org).bind(j.p.unit.as_uuid()).bind(id).bind(application).fetch_one(&mut *tx).await.unwrap();
    let follow_ups: Vec<Uuid> = sqlx::query_scalar(
        "SELECT s.id FROM assessment_submissions s JOIN stage_automation_runs r
         ON r.organization_id=s.organization_id AND r.business_unit_id=s.business_unit_id
           AND r.application_id=s.application_id AND r.id=s.automation_run_id
         WHERE s.organization_id=$1 AND s.business_unit_id=$2 AND s.application_id=$3
           AND s.template_id=$4 AND s.invited_transition_id=$5 AND r.transition_id=$5
           AND r.status='sent' AND r.completed_at IS NOT NULL AND r.attempts=0",
    )
    .bind(j.p.org)
    .bind(j.p.unit.as_uuid())
    .bind(application)
    .bind(next["id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .bind(result.3)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(follow_ups.len(), 1);
    let invitations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task
        WHERE task_queue_name='assessments.invitation_email' AND canonical_organization_id=$1
          AND canonical_input->>'submission_id'=$2",
    )
    .bind(j.p.org)
    .bind(follow_ups[0].to_string())
    .fetch_one(&j.p.owner)
    .await
    .unwrap();
    assert_eq!(invitations, 1);
    tx.commit().await.unwrap();
    assert_eq!(result.0, "timed_out");
    assert!(result.1);
    assert_eq!(result.2, target);
    assert_eq!((result.4, result.5), (2, 1));
    let stage_jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name='pipeline.stage_entry'
            AND canonical_organization_id=$1 AND canonical_input->>'transition_id'=$2",
    )
    .bind(j.p.org)
    .bind(result.3.to_string())
    .fetch_one(&j.p.owner)
    .await
    .unwrap();
    assert_eq!(stage_jobs, 1);
    let finalizers: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name='assessments.finalize'
            AND canonical_organization_id=$1 AND canonical_input->>'submission_id'=$2 AND state='succeeded'")
            .bind(j.p.org).bind(id.to_string()).fetch_one(&j.p.owner).await.unwrap();
    assert_eq!(finalizers, i64::from(!lost));
}

#[tokio::test]
async fn protected_stage_work_finishes_with_candidate_links_disabled() {
    use ats_core::email::{EmailBackend, EmailSettings, Mailbox};
    let mut j = Box::pin(Journey::new()).await;
    let key = j.config.assessment_link_key.take().unwrap();
    j.config.email = Some(EmailSettings {
        from: Mailbox::new("sender@example.test").unwrap(),
        backend: EmailBackend::Smtp(testing::mailpit::Mailpit::from_env().smtp_settings()),
    });
    let prepared = Box::pin(PreparedApi::prepare(&j.config)).await.unwrap();
    let router = prepared.router();
    let mut tx = j.transaction().await;
    sqlx::query(
        "UPDATE jobs SET status='open', opened_at=now(), approved_title=title
        WHERE organization_id=$1 AND business_unit_id=$2",
    )
    .bind(j.p.org)
    .bind(j.p.unit.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    let (application, job, from, target): (Uuid, Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT a.id,a.job_id,a.current_stage_id,s.id FROM applications a JOIN pipeline_stages s
         ON s.organization_id=a.organization_id AND s.business_unit_id=a.business_unit_id AND s.job_id=a.job_id
         WHERE a.organization_id=$1 AND a.business_unit_id=$2 AND s.default_key='interview'
         AND a.id::text=$3"
    ).bind(j.p.org).bind(j.p.unit.as_uuid()).bind(j.paths[0].split('/').nth(2).unwrap())
        .fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    j.staff(&router,"PATCH",&format!("/jobs/{job}/stages/{target}"),Some(&json!({
        "entry_automations":[
            {"type":"send_candidate_email","subject":"Interview","body":"Welcome to the interview."},
            {"type":"send_assessment","template_id":j.template["template_id"]}
        ]
    })),200).await;
    j.staff(
        &router,
        "POST",
        &format!("/applications/{application}/move-stage"),
        Some(&json!({
            "from_stage_id":from,"to_stage_id":target,"expected_revision":0
        })),
        200,
    )
    .await;
    drop(router);
    let mut tx = j.transaction().await;
    let transition: Uuid = sqlx::query_scalar(
        "SELECT DISTINCT transition_id FROM stage_automation_runs WHERE organization_id=$1
            AND business_unit_id=$2 AND application_id=$3",
    )
    .bind(j.p.org)
    .bind(j.p.unit.as_uuid())
    .bind(application)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    wait_for_stage_lease(&j, prepared, transition, 1).await;

    let mut tx = j.transaction().await;
    let runs: Vec<(String, String, i32)> = sqlx::query_as(
        "SELECT automation_json->>'type', status::text, attempts FROM stage_automation_runs
          WHERE organization_id=$1 AND business_unit_id=$2 AND application_id=$3
            AND transition_id=$4 ORDER BY 1",
    )
    .bind(j.p.org)
    .bind(j.p.unit.as_uuid())
    .bind(application)
    .bind(transition)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        runs,
        [
            ("send_assessment".into(), "pending".into(), 0),
            ("send_candidate_email".into(), "sent".into(), 1),
        ]
    );
    let pending: Uuid = sqlx::query_scalar(
        "UPDATE stage_automation_runs SET created_at=now()-interval '16 minutes'
          WHERE organization_id=$1 AND business_unit_id=$2 AND application_id=$3
            AND transition_id=$4 AND status='pending' RETURNING id",
    )
    .bind(j.p.org)
    .bind(j.p.unit.as_uuid())
    .bind(application)
    .bind(transition)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM assessment_submissions WHERE organization_id=$1
          AND business_unit_id=$2 AND application_id=$3",
    )
    .bind(j.p.org)
    .bind(j.p.unit.as_uuid())
    .bind(application)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(before, 0);
    tx.commit().await.unwrap();

    j.config.assessment_link_key = Some(key);
    let restarted = Box::pin(PreparedApi::prepare(&j.config)).await.unwrap();
    wait_for_stage_lease(&j, restarted, transition, 2).await;
    let mut tx = j.transaction().await;
    let sent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM stage_automation_runs WHERE organization_id=$1
          AND business_unit_id=$2 AND application_id=$3 AND transition_id=$4
          AND status='sent' AND completed_at IS NOT NULL
          AND ((id=$5 AND attempts=0) OR (automation_json->>'type'='send_candidate_email' AND attempts=1))",
    ).bind(j.p.org).bind(j.p.unit.as_uuid()).bind(application).bind(transition).bind(pending)
        .fetch_one(&mut *tx).await.unwrap();
    assert_eq!(sent, 2);
    let submissions: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, automation_run_id FROM assessment_submissions WHERE organization_id=$1
          AND business_unit_id=$2 AND application_id=$3",
    )
    .bind(j.p.org)
    .bind(j.p.unit.as_uuid())
    .bind(application)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].1, Some(pending));
    let invitations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name='assessments.invitation_email'
            AND canonical_organization_id=$1 AND canonical_input->>'submission_id'=$2",
    )
    .bind(j.p.org)
    .bind(submissions[0].0.to_string())
    .fetch_one(&j.p.owner)
    .await
    .unwrap();
    assert_eq!(invitations, 1);
}

async fn wait_for_stage_lease(j: &Journey, prepared: PreparedApi, transition: Uuid, expected: i64) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(prepared.serve(listener, async move {
        let _ = stopped.await;
    }));
    let completed = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM underway.task WHERE canonical_organization_id=$1
                    AND task_queue_name='pipeline.stage_entry' AND canonical_input->>'transition_id'=$2
                    AND state='succeeded'",
            ).bind(j.p.org).bind(transition.to_string()).fetch_one(&j.p.owner).await.unwrap();
            if count == expected { break; }
            tokio::task::yield_now().await;
        }
    }).await;
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    completed.expect("stage entry must complete and acknowledge the scoped lease");
}

/// Panics on the first invitation and reports every other piece of work.
struct PanicsOnce {
    panicked: std::sync::atomic::AtomicBool,
    handled: tokio::sync::mpsc::UnboundedSender<&'static str>,
}

impl ats_core::queue::AssessmentHandler for PanicsOnce {
    fn handle(
        &self,
        work: ats_core::queue::AssessmentWork,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, ()>> + Send + '_>> {
        use ats_core::queue::AssessmentWork;
        use std::sync::atomic::Ordering;
        Box::pin(async move {
            let kind = match work {
                AssessmentWork::Invitation(_) => {
                    assert!(
                        self.panicked.swap(true, Ordering::SeqCst),
                        "the first invitation panics"
                    );
                    "invitation"
                }
                AssessmentWork::Finalize(_) => "finalize",
                AssessmentWork::Sweep => "sweep",
                AssessmentWork::Overdue => "overdue",
            };
            let _ = self.handled.send(kind);
            Ok(true)
        })
    }
}

async fn handled(work: &mut tokio::sync::mpsc::UnboundedReceiver<&'static str>, kind: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while work.recv().await.expect("the lanes stopped") != kind {}
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} work after the panic"));
}

#[tokio::test]
async fn a_panic_in_one_protected_lane_stops_no_lane_for_good() {
    let j = Box::pin(Journey::new()).await;
    let router = Box::pin(PreparedApi::prepare(&j.config))
        .await
        .unwrap()
        .router();
    j.send(&router, 0).await;
    let later = j.send(&router, 1).await;
    let (handled_work, mut work) = tokio::sync::mpsc::unbounded_channel();
    let lanes = tokio::spawn(ats_workers::assessments::run_lanes(
        j.runtime.clone(),
        j.pool.clone(),
        Arc::new(PanicsOnce {
            panicked: false.into(),
            handled: handled_work,
        }),
    ));
    // The first invitation stays leased, so this one is the second: the lane runs again.
    handled(&mut work, "invitation").await;
    // Another lane still takes work that arrives after the panic.
    let past = jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - 3600).unwrap();
    at_test_time(past, j.start(&router, later)).await;
    handled(&mut work, "finalize").await;
    lanes.abort();
}
