//! Stage-entry automations served end to end by a restricted protected login with the
//! assessment runner disabled: permit-bound enqueue, scoped lease, delivery and recovery, with
//! no direct access to the queue relations.

use std::str::FromStr;

use ats_core::{
    db,
    queue::{
        OrdinaryQueue, PROTECTED_QUEUE_SQL, ProtectedQueueRuntime, QUEUE_AUTHORITY_SQL,
        QueueBackend, QueueLease, RunOutcome, StageEntryProducer, run_one,
    },
    testing::TestDatabase,
};
use serde_json::json;
use sqlx::{Connection, Executor, PgConnection, PgPool, postgres::PgConnectOptions};
use uuid::Uuid;

struct Login {
    admin: PgConnectOptions,
    name: String,
    password: String,
}

impl Login {
    async fn create() -> Self {
        let admin = PgConnectOptions::from_str(
            &std::env::var("TEST_DATABASE_URL")
                .or_else(|_| std::env::var("DATABASE_URL"))
                .unwrap(),
        )
        .unwrap();
        let name = format!("queue_test_{}", Uuid::new_v4().simple());
        let password = Uuid::new_v4().simple().to_string();
        let mut conn = PgConnection::connect_with(&admin).await.unwrap();
        conn.execute(
            format!("CREATE ROLE \"{name}\" LOGIN PASSWORD '{password}' NOSUPERUSER NOCREATEROLE NOBYPASSRLS")
                .as_str(),
        )
        .await
        .unwrap();
        // Dropping a test database ends the sessions of the roles the test role inherits. A
        // session of this login, such as a foreign data wrapper connection that is still
        // closing, would otherwise block the drop.
        conn.execute(format!(r#"GRANT "{name}" TO CURRENT_USER WITH INHERIT TRUE"#).as_str())
            .await
            .unwrap();
        Self {
            admin,
            name,
            password,
        }
    }

    async fn connect(&self, db: &TestDatabase) -> PgConnection {
        PgConnection::connect_with(
            &db.connect_options()
                .username(&self.name)
                .password(&self.password),
        )
        .await
        .unwrap()
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        let admin = self.admin.clone();
        let name = self.name.clone();
        let result = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let mut conn = PgConnection::connect_with(&admin).await?;
                    conn.execute(format!("DROP ROLE IF EXISTS \"{name}\"").as_str())
                        .await?;
                    conn.close().await
                })
        })
        .join();
        if !std::thread::panicking() {
            result.unwrap().unwrap();
        }
    }
}

struct Authority {
    database: TestDatabase,
    reader: Login,
    owner: Login,
}

impl Authority {
    async fn create(installation: Uuid) -> Self {
        let owner = Login::create().await;
        let reader = Login::create().await;
        let database = TestDatabase::create().await;
        let mut provisioner = PgConnection::connect_with(&database.connect_options())
            .await
            .unwrap();
        sqlx::raw_sql(&format!(
            "REVOKE CONNECT ON DATABASE \"{0}\" FROM PUBLIC;
             GRANT CONNECT, CREATE ON DATABASE \"{0}\" TO \"{1}\";
             GRANT CONNECT ON DATABASE \"{0}\" TO \"{2}\";",
            database.name(),
            owner.name,
            reader.name,
        ))
        .execute(&mut provisioner)
        .await
        .unwrap();
        provisioner.close().await.unwrap();
        let mut connection = owner.connect(&database).await;
        sqlx::raw_sql(QUEUE_AUTHORITY_SQL)
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO queue_approval.reader(login_name,installation_id) VALUES ($1::name,$2)",
        )
        .bind(&reader.name)
        .bind(installation)
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::raw_sql(&format!(
            "GRANT USAGE ON SCHEMA queue_approval TO \"{0}\";
             GRANT SELECT ON queue_approval.current_approval TO \"{0}\";
             GRANT EXECUTE ON FUNCTION queue_approval.read_current() TO \"{0}\";",
            reader.name,
        ))
        .execute(&mut connection)
        .await
        .unwrap();
        connection.close().await.unwrap();
        Self {
            database,
            reader,
            owner,
        }
    }

    async fn connect(&self) -> PgConnection {
        self.owner.connect(&self.database).await
    }

    async fn set_approval(&self, installation: Uuid, login: &Login, baseline: &serde_json::Value) {
        let mut connection = self.connect().await;
        sqlx::query(
            "INSERT INTO queue_approval.approval(installation_id,login_name,revision,digest)
             VALUES($1,$2::name,1,sha256(convert_to($3::jsonb::text,'UTF8')))",
        )
        .bind(installation)
        .bind(&login.name)
        .bind(baseline)
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO queue_approval.disposition(installation_id,login_name,state,revision,digest)
             SELECT installation_id,login_name,'pending',revision,digest FROM queue_approval.approval
             WHERE installation_id=$1 AND login_name=$2::name",
        ).bind(installation).bind(&login.name)
            .execute(&mut connection).await.unwrap();
        let reopened: bool = sqlx::query_scalar(
            "SELECT queue_approval.reconcile($1,$2::name,1,sha256(convert_to($3::jsonb::text,'UTF8')))",
        )
        .bind(installation)
        .bind(&login.name)
        .bind(baseline)
        .fetch_one(&mut connection)
        .await
        .unwrap();
        assert!(reopened);
        connection.close().await.unwrap();
    }

    async fn install_reader(&self, tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) {
        // The server process reaches its own authenticated loopback listener. The
        // authority login has only view access in the separate disposable database.
        let port = self.database.connect_options().get_port();
        sqlx::raw_sql(&format!(
            "CREATE SERVER queue_authority FOREIGN DATA WRAPPER postgres_fdw
             OPTIONS (host '127.0.0.1', port '{port}', dbname '{database}');
             CREATE USER MAPPING FOR CURRENT_USER SERVER queue_authority
             OPTIONS (user '{reader}', password '{password}');
             CREATE FOREIGN TABLE queue_runtime.current_approval (
                 installation_id uuid NOT NULL, login_name name NOT NULL, revision bigint NOT NULL,
                 digest bytea NOT NULL, admission_open boolean NOT NULL
             ) SERVER queue_authority OPTIONS (schema_name 'queue_approval', table_name 'current_approval');
             REVOKE ALL ON FOREIGN SERVER queue_authority FROM PUBLIC;
             REVOKE ALL ON queue_runtime.current_approval FROM PUBLIC;",
            database=self.database.name(), reader=self.reader.name, password=self.reader.password,
        )).execute(&mut **tx).await.unwrap();
    }
}

async fn install(
    owner: &PgPool,
    login: &Login,
    installation: Uuid,
    org: Uuid,
    authority: Option<&Authority>,
) {
    let mut tx = owner.begin().await.unwrap();
    sqlx::raw_sql(PROTECTED_QUEUE_SQL)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO queue_runtime.installation (installation_id, cutover_revision) VALUES ($1, 1)",
    )
    .bind(installation)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(&format!(
        "GRANT USAGE ON SCHEMA queue_runtime TO \"{0}\";
         GRANT EXECUTE ON FUNCTION queue_runtime.ready(uuid), queue_runtime.claim(text, uuid),
            queue_runtime.reclaim(text, uuid), queue_runtime.renew(text, uuid, uuid, integer, uuid),
            queue_runtime.complete(text, uuid, uuid, integer, uuid), queue_runtime.fail(text, uuid, uuid, integer, uuid),
            queue_runtime.defer(text, uuid, uuid, integer, uuid),
            queue_runtime.stage_entry_recovery_eligible(uuid, uuid), queue_runtime.enqueue_stage_entry(uuid, uuid),
            queue_runtime.authorize_stage_entry(uuid, uuid, text, uuid, bytea) TO \"{0}\";",
        login.name,
    )).execute(&mut *tx).await.unwrap();
    // An independently specified expected signature/binding list for the deterministic fixture.
    let baseline = json!({
        "routines": [
            "queue_runtime.authorize_stage_entry(uuid, uuid, text, uuid, bytea)",
            "queue_runtime.claim(text, uuid)",
            "queue_runtime.complete(text, uuid, uuid, integer, uuid)",
            "queue_runtime.defer(text, uuid, uuid, integer, uuid)",
            "queue_runtime.enqueue_stage_entry(uuid, uuid)",
            "queue_runtime.fail(text, uuid, uuid, integer, uuid)",
            "queue_runtime.ready(uuid)",
            "queue_runtime.reclaim(text, uuid)",
            "queue_runtime.renew(text, uuid, uuid, integer, uuid)",
            "queue_runtime.stage_entry_recovery_eligible(uuid, uuid)"],
        "bindings": [
            {"queue":"pipeline.stage_entry", "operation":"claim", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"complete", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"defer", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"enqueue", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"fail", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"reclaim", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"recovery", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"renew", "scope":"organization", "organization_id":org}
        ]
    });
    sqlx::query(
        "INSERT INTO queue_runtime.local_approval (login_name, revision, digest, admission_open)
        VALUES ($1::name, 1, sha256(convert_to($2::jsonb::text, 'UTF8')), true)",
    )
    .bind(&login.name)
    .bind(&baseline)
    .execute(&mut *tx)
    .await
    .unwrap();
    for operation in [
        "claim", "complete", "reclaim", "recovery", "renew", "fail", "defer", "enqueue",
    ] {
        sqlx::query("INSERT INTO queue_runtime.binding (login_name, queue_name, operation, scope, organization_id)
            VALUES ($1::name, 'pipeline.stage_entry', $2, 'organization', $3)")
            .bind(&login.name).bind(operation).bind(org).execute(&mut *tx).await.unwrap();
    }
    if let Some(authority) = authority {
        authority.set_approval(installation, login, &baseline).await;
        authority.install_reader(&mut tx).await;
    } else {
        // A forged local mirror is solely a negative fixture.
        sqlx::raw_sql(
            "CREATE TABLE queue_runtime.current_approval (
        installation_id uuid NOT NULL, login_name name NOT NULL, revision bigint NOT NULL,
        digest bytea NOT NULL, admission_open boolean NOT NULL,
        PRIMARY KEY (installation_id, login_name));",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO queue_runtime.current_approval
        SELECT $1, login_name, revision, digest, admission_open FROM queue_runtime.local_approval",
        )
        .bind(installation)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

use std::{sync::Arc, time::Duration};

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{ApplicationId, JobId, PipelineStageId};
use ats_core::pipeline::{applications, automations, stages};
use ats_core::repo::{self, candidates::CreatedBy};
use ats_core::testing;
use ats_workers::stage_entry::{
    ProtectedStageEntryDispatch, ProtectedStageEntryHandler, StageEntrySettings,
};

type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

struct OrgBackend<'a> {
    runtime: &'a ProtectedQueueRuntime,
    org: Uuid,
}

impl QueueBackend for OrgBackend<'_> {
    fn claim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, db::DbError>> {
        Box::pin(self.runtime.claim(queue, Some(self.org)))
    }
    fn reclaim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, db::DbError>> {
        Box::pin(self.runtime.reclaim(queue, Some(self.org)))
    }
    fn renew<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, db::DbError>> {
        Box::pin(self.runtime.renew(lease))
    }
    fn complete<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, db::DbError>> {
        Box::pin(self.runtime.complete(lease))
    }
    fn fail<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, db::DbError>> {
        Box::pin(self.runtime.fail(lease))
    }
    fn defer<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, db::DbError>> {
        Box::pin(self.runtime.defer(lease))
    }
}

#[tokio::test]
async fn a_restricted_serving_login_enqueues_delivers_and_recovers_stage_entry_work() {
    let login = Login::create().await;
    let installation = Uuid::new_v4();
    let authority = Authority::create(installation).await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let (organization, unit) = testing::create_organization(&owner, "protected-stage-entry").await;
    let user = testing::insert_user(
        &owner,
        organization,
        "owner@example.test",
        OrgRole::Owner,
        None,
    )
    .await;
    let now: jiff::Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &owner,
        organization,
        unit,
        user,
        "Example Candidate",
        "candidate@example.test",
        now,
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&owner, organization, unit, candidate, user, now)
            .await;
    let job = JobId::from_uuid(fixture.job_id);
    let target = PipelineStageId::from_uuid(fixture.interview_stage_id);
    let mut tx = testing::tenant_tx(&owner, organization).await;
    stages::update(
        &mut tx,
        unit,
        job,
        target,
        stages::StagePatch {
            name: None,
            after_stage_id: None,
            entry_automations: Some(vec![stages::Automation::SendCandidateEmail {
                id: Uuid::new_v4(),
                subject: "Hello {{candidate_name}}".into(),
                body: "Interview details".into(),
            }]),
            expected_entry_automations: None,
        },
        now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let org = organization.as_uuid();
    install(&owner, &login, installation, org, Some(&authority)).await;
    let generation = Uuid::new_v4();
    sqlx::query("INSERT INTO queue_runtime.producer_key (login_name, generation, mac_key) VALUES ($1::name, $2, $3)")
        .bind(&login.name)
        .bind(generation)
        .bind([7_u8; 32].as_slice())
        .execute(&owner)
        .await
        .unwrap();
    sqlx::query("INSERT INTO queue_runtime.stage_entry_policy (execution_timeout) VALUES (interval '2 hours')")
        .execute(&owner)
        .await
        .unwrap();
    sqlx::query("UPDATE queue_runtime.installation SET complete = true")
        .execute(&owner)
        .await
        .unwrap();
    sqlx::query("INSERT INTO underway.task_queue(name) VALUES ('pipeline.stage_entry')")
        .execute(&owner)
        .await
        .unwrap();
    sqlx::raw_sql(&format!(
        "GRANT USAGE ON SCHEMA public TO \"{0}\";
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO \"{0}\";
         GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO \"{0}\";",
        login.name
    ))
    .execute(&owner)
    .await
    .unwrap();
    let serving = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with(
            database
                .connect_options()
                .username(&login.name)
                .password(&login.password),
        )
        .await
        .unwrap();
    let runtime = ProtectedQueueRuntime::connect(serving.clone(), installation)
        .await
        .unwrap();

    // The serving role never reads the queue relations directly.
    assert!(
        sqlx::query("SELECT 1 FROM underway.task")
            .execute(&serving)
            .await
            .is_err()
    );

    let dispatch = ProtectedStageEntryDispatch::new(StageEntryProducer::new(
        installation,
        generation,
        [7_u8; 32],
    ));
    let mut tx = testing::tenant_tx(&serving, organization).await;
    applications::move_stage(
        &mut tx,
        unit,
        applications::Move {
            job: None,
            to_stage: target,
            items: vec![applications::MoveItem {
                application: ApplicationId::from_uuid(fixture.application_id),
                from_stage: PipelineStageId::from_uuid(fixture.applied_stage_id),
                expected_revision: 0,
            }],
            moved_by: CreatedBy::User(user).into(),
            trace_id: None,
            at: now,
            candidate_message_provenance: None,
        },
        &dispatch,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let tasks = |owner: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'",
        )
        .fetch_one(&owner)
        .await
        .unwrap()
    };
    assert_eq!(tasks(owner.clone()).await, 1);

    // An enqueue without a permit from the trusted domain operation is refused.
    let mut tx = testing::tenant_tx(&owner, organization).await;
    let transition = repo::applications::history(&mut tx, unit, job, fixture.application_id)
        .await
        .unwrap()[0]
        .id
        .as_uuid();
    tx.commit().await.unwrap();
    let refused = sqlx::query("SELECT queue_runtime.enqueue_stage_entry($1, $2)")
        .bind(org)
        .bind(transition)
        .execute(&serving)
        .await;
    assert!(refused.is_err());
    assert_eq!(tasks(owner.clone()).await, 1);

    // A lost task is recovered once, and a task that already exists suppresses another.
    sqlx::query("DELETE FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'")
        .execute(&owner)
        .await
        .unwrap();
    let clock = Arc::new(ManualClock::new("2026-02-01T00:00:00Z".parse().unwrap()));
    for _ in 0..2 {
        automations::recover(&serving, clock.as_ref(), &dispatch, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(tasks(owner.clone()).await, 1);
    }

    let sender = Arc::new(RecordingEmailSender::new());
    let handler = ProtectedStageEntryHandler::new(
        serving.clone(),
        StageEntrySettings {
            assessments: None,
            keys: ats_core::testing::digest_keys(),
            sender: Some(sender.clone()),
            clock: clock.clone(),
            public_origin: Some("https://ats.example.test".into()),
            lock_timeout: Duration::from_secs(2),
            send_deadline: Duration::from_secs(30),
        },
    );
    let backend = OrgBackend {
        runtime: &runtime,
        org,
    };
    let outcome = run_one(&backend, OrdinaryQueue::StageEntry, &handler)
        .await
        .unwrap();
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(sender.sent().len(), 1);
    let state: String = sqlx::query_scalar(
        "SELECT state::text FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!(state, "succeeded");
    let mut tx = testing::tenant_tx(&owner, organization).await;
    let runs = repo::stage_automation_runs::summaries(&mut tx, unit, fixture.application_id)
        .await
        .unwrap();
    assert!(runs.iter().all(|run| run.status == "sent") && runs.len() == 1);
    tx.commit().await.unwrap();
    // A bulk move records its permits and enqueues its tasks in set-based statements.
    ats_core::jobs::testing::set_job_status(&owner, job, ats_core::jobs::JobStatus::Open, now)
        .await;
    let mut items = Vec::new();
    let mut candidates = Vec::new();
    for email in ["second@example.test", "third@example.test"] {
        let candidate = testing::insert_candidate(
            &owner,
            organization,
            unit,
            user,
            "Another Candidate",
            email,
            now,
        )
        .await;
        let mut tx = testing::tenant_tx(&serving, organization).await;
        let application = applications::create(
            &mut tx,
            unit,
            applications::Intake {
                job,
                candidate,
                created_by: CreatedBy::User(user),
                dispatch: applications::Dispatch::Enqueue,
                source: "staff",
                referral_link: None,
                trace_id: None,
                at: now,
            },
            &dispatch,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        candidates.push(candidate);
        items.push(applications::MoveItem {
            application,
            from_stage: PipelineStageId::from_uuid(fixture.applied_stage_id),
            expected_revision: 0,
        });
    }
    let task_transitions = |owner: PgPool| async move {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT (input->'step_input'->>'transition_id')::uuid FROM underway.task
             WHERE task_queue_name = 'pipeline.stage_entry' ORDER BY 1",
        )
        .fetch_all(&owner)
        .await
        .unwrap()
    };
    let mut expected = task_transitions(owner.clone()).await;
    let moved: Vec<_> = items.iter().map(|item| item.application).collect();
    let mut tx = testing::tenant_tx(&serving, organization).await;
    applications::move_stage(
        &mut tx,
        unit,
        applications::Move {
            job: Some(job),
            to_stage: target,
            items,
            moved_by: CreatedBy::User(user).into(),
            trace_id: None,
            at: now,
            candidate_message_provenance: None,
        },
        &dispatch,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    // One task of the first move, one of each intake, and one of each moved application.
    assert_eq!(tasks(owner.clone()).await, 5);
    // The bulk move's two new tasks name its own transitions, one for each application.
    let mut tx = testing::tenant_tx(&owner, organization).await;
    for application in moved {
        let entered: Vec<_> =
            repo::applications::history(&mut tx, unit, job, application.as_uuid())
                .await
                .unwrap()
                .into_iter()
                .filter(|transition| transition.to_stage_id == target.as_uuid())
                .collect();
        assert_eq!(entered.len(), 1);
        expected.push(entered[0].id.as_uuid());
    }
    tx.commit().await.unwrap();
    expected.sort();
    assert_eq!(task_transitions(owner.clone()).await, expected);

    // A notice wakes the waiting run through the same permit and fixed operation.
    sqlx::query("DELETE FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry' AND state = 'pending'")
        .execute(&owner)
        .await
        .unwrap();
    // The protected layout gives the serving login no other queue, so the owner imports.
    let mut tx = testing::tenant_tx(&owner, organization).await;
    ats_core::repo::privacy_notice::put(
        &mut tx,
        unit,
        candidates[0],
        &ats_core::privacy::notice::NoticeState {
            status: Some(ats_core::privacy::notice::NoticeStatus::Pending),
            due_at: Some(ats_core::outreach::notice_deadline(now)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    ats_core::repo::outreach::save_profile(
        &mut tx,
        unit,
        candidates[0],
        ats_core::repo::outreach::ProfileWrite {
            facts: &Default::default(),
            basis: None,
            due_at: Some(ats_core::outreach::notice_deadline(now)),
            by: CreatedBy::User(user),
            at: now,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&serving, organization).await;
    ats_core::privacy::notice::record(
        &mut tx,
        unit,
        candidates[0],
        ats_core::privacy::audit::ReceivedVia::InPerson,
        now,
        &ats_core::privacy::notice::AuditContext {
            actor: ats_core::privacy::audit::Actor::User(user),
            trace_id: None,
        },
        now,
        &dispatch,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (attempts, timeout): (i32, String) = sqlx::query_as(
        "SELECT (retry_policy).max_attempts, timeout::text FROM underway.task
         WHERE task_queue_name = 'pipeline.stage_entry' AND state = 'pending'",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!((attempts, timeout.as_str()), (6, "02:00:00"));
    serving.close().await;
    owner.close().await;
}
