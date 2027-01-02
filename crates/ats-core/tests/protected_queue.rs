//! Deterministic protected-queue lifecycle fixture with restricted serving and authority
//! logins in distinct databases. A local approval mirror is only a negative fixture.

use std::{str::FromStr, time::Duration};

use ats_core::{
    db,
    queue::ProtectedWebhookQueue,
    queue::{
        OrdinaryQueue, PROTECTED_QUEUE_SQL, ProtectedQueueRuntime, ProtectedStageEntryQueue,
        QUEUE_AUTHORITY_SQL, QueueBackend, QueueHandler, RunOutcome, StageEntryInput,
        StageEntryProducer, StageEntryPurpose, StageEntryQueue, StageEntryRecovery, run_one,
    },
    testing::TestDatabase,
    webhooks::{DispatchInput, WebhookQueue},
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
        sqlx::query("SELECT queue_approval.publish($1,$2::name,1,sha256(convert_to($3::jsonb::text,'UTF8')))")
            .bind(installation)
            .bind(&login.name)
            .bind(baseline)
            .execute(&mut connection)
            .await
            .unwrap();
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
            queue_runtime.stage_entry_recovery_eligible(uuid, uuid) TO \"{0}\";",
        login.name,
    )).execute(&mut *tx).await.unwrap();
    // An independently specified expected signature/binding list for the deterministic fixture.
    let baseline = json!({
        "routines": ["queue_runtime.claim(text, uuid)", "queue_runtime.complete(text, uuid, uuid, integer, uuid)",
            "queue_runtime.defer(text, uuid, uuid, integer, uuid)", "queue_runtime.fail(text, uuid, uuid, integer, uuid)",
            "queue_runtime.ready(uuid)", "queue_runtime.reclaim(text, uuid)", "queue_runtime.renew(text, uuid, uuid, integer, uuid)",
            "queue_runtime.stage_entry_recovery_eligible(uuid, uuid)"],
        "bindings": [
            {"queue":"pipeline.stage_entry", "operation":"claim", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"complete", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"defer", "scope":"organization", "organization_id":org},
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
        "claim", "complete", "reclaim", "recovery", "renew", "fail", "defer",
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

async fn insert_task(owner: &PgPool, org: Uuid, transition: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    let canonical = json!({"organization_id": org, "transition_id": transition});
    sqlx::query("INSERT INTO underway.task (id, task_queue_name, input, canonical_organization_id, canonical_input,
        retry_policy) VALUES ($1, 'pipeline.stage_entry', jsonb_build_object('job_id',$1::uuid,'step_index',0,'step_input',$3::jsonb),
        $2, $3, ROW(6,30000,900000,2.0)::underway.task_retry_policy)")
        .bind(id).bind(org).bind(canonical).execute(owner).await.unwrap();
    id
}

#[tokio::test]
async fn scoped_worker_refuses_incomplete_cutover_and_fences_old_attempts() {
    let login = Login::create().await;
    let installation = Uuid::new_v4();
    let authority = Authority::create(installation).await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let org = Uuid::new_v4();
    let other_org = Uuid::new_v4();
    let transition = Uuid::new_v4();
    install(&owner, &login, installation, org, Some(&authority)).await;
    let mut serving = login.connect(&database).await;
    let complete = "SELECT queue_runtime.complete('pipeline.stage_entry',$1,$2,$3,$4)";
    let claim =
        "SELECT task_id, attempt_number, token FROM queue_runtime.claim('pipeline.stage_entry',$1)";
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT queue_runtime.ready($1)")
            .bind(installation)
            .fetch_one(&mut serving)
            .await
            .is_err()
    );
    assert!(
        sqlx::query_as::<_, (Uuid, i32, Uuid)>(claim)
            .bind(org)
            .fetch_optional(&mut serving)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("SELECT * FROM underway.task")
            .execute(&mut serving)
            .await
            .is_err()
    );

    sqlx::query("UPDATE queue_runtime.installation SET complete = true")
        .execute(&owner)
        .await
        .unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT queue_runtime.ready($1)")
            .bind(installation)
            .fetch_one(&mut serving)
            .await
            .unwrap()
    );
    sqlx::query("INSERT INTO underway.task_queue(name) VALUES ('pipeline.stage_entry')")
        .execute(&owner)
        .await
        .unwrap();
    let other_id = insert_task(&owner, other_org, transition).await;
    let id = insert_task(&owner, org, transition).await;
    assert!(
        sqlx::query_as::<_, (Uuid, i32, Uuid)>(claim)
            .bind(other_org)
            .fetch_optional(&mut serving)
            .await
            .is_err()
    );
    // A requested identity in the bound organization cannot take a lock on another tenant's
    // task even when the caller knows its ID. The owner keeps that row locked throughout.
    let mut held = owner.begin().await.unwrap();
    sqlx::query("SELECT id FROM underway.task WHERE id = $1 FOR UPDATE")
        .bind(other_id)
        .execute(&mut *held)
        .await
        .unwrap();
    sqlx::query("SET statement_timeout = '1s'")
        .execute(&mut serving)
        .await
        .unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>(complete)
            .bind(org)
            .bind(other_id)
            .bind(1_i32)
            .bind(Uuid::new_v4())
            .fetch_one(&mut serving)
            .await
            .unwrap()
    );
    held.rollback().await.unwrap();
    sqlx::query("RESET statement_timeout")
        .execute(&mut serving)
        .await
        .unwrap();
    let (claimed, first, old_token) = sqlx::query_as::<_, (Uuid, i32, Uuid)>(claim)
        .bind(org)
        .fetch_one(&mut serving)
        .await
        .unwrap();
    assert_eq!((claimed, first), (id, 1));
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT queue_runtime.stage_entry_recovery_eligible($1,$2)")
            .bind(org)
            .bind(transition)
            .fetch_one(&mut serving)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE underway.task SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = $1")
        .bind(id).execute(&owner).await.unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>(complete)
            .bind(org)
            .bind(id)
            .bind(first)
            .bind(old_token)
            .fetch_one(&mut serving)
            .await
            .unwrap()
    );
    let (reclaimed, second, new_token) = sqlx::query_as::<_, (Uuid,i32,Uuid)>(
        "SELECT task_id, attempt_number, token FROM queue_runtime.reclaim('pipeline.stage_entry',$1)")
        .bind(org).fetch_one(&mut serving).await.unwrap();
    assert_eq!((reclaimed, second), (id, 2));
    assert_ne!(old_token, new_token);
    assert!(
        !sqlx::query_scalar::<_, bool>(complete)
            .bind(org)
            .bind(id)
            .bind(first)
            .bind(old_token)
            .fetch_one(&mut serving)
            .await
            .unwrap()
    );
    assert!(
        sqlx::query_scalar::<_, bool>(complete)
            .bind(org)
            .bind(id)
            .bind(second)
            .bind(new_token)
            .fetch_one(&mut serving)
            .await
            .unwrap()
    );
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT queue_runtime.stage_entry_recovery_eligible($1,$2)")
            .bind(org)
            .bind(transition)
            .fetch_one(&mut serving)
            .await
            .unwrap()
    );
    // A stale exhausted final attempt does not suppress recovery. A live final attempt does.
    let final_transition = Uuid::new_v4();
    let final_id = insert_task(&owner, org, final_transition).await;
    sqlx::query("UPDATE underway.task SET retry_policy = ROW(1,30000,900000,2.0)::underway.task_retry_policy WHERE id = $1")
        .bind(final_id).execute(&owner).await.unwrap();
    let serving_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            database
                .connect_options()
                .username(&login.name)
                .password(&login.password),
        )
        .await
        .unwrap();
    let runtime = ProtectedQueueRuntime::connect(serving_pool.clone(), installation)
        .await
        .unwrap();
    let lease = runtime
        .claim(OrdinaryQueue::StageEntry, Some(org))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.task_id(), final_id);
    assert_eq!(
        lease.input(),
        &json!({"organization_id": org, "transition_id": final_transition})
    );
    let recovery = ProtectedStageEntryQueue;
    let final_input = StageEntryInput {
        organization_id: org,
        transition_id: final_transition,
    };
    assert!(
        !recovery
            .recovery_eligible(&mut serving, &final_input)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE underway.task SET lease_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(final_id).execute(&owner).await.unwrap();
    assert!(
        recovery
            .recovery_eligible(&mut serving, &final_input)
            .await
            .unwrap()
    );
    assert!(
        runtime
            .reclaim(OrdinaryQueue::StageEntry, Some(org))
            .await
            .unwrap()
            .is_none()
    );
    assert!(!runtime.complete(&lease).await.unwrap());
    owner
        .execute(format!("GRANT SELECT(input) ON underway.task TO \"{}\"", login.name).as_str())
        .await
        .unwrap();
    assert!(
        ProtectedQueueRuntime::connect(serving_pool.clone(), installation)
            .await
            .is_err()
    );
    owner
        .execute(
            format!(
                "REVOKE SELECT(input) ON underway.task FROM \"{}\"",
                login.name
            )
            .as_str(),
        )
        .await
        .unwrap();
    assert!(
        ProtectedQueueRuntime::connect(serving_pool.clone(), installation)
            .await
            .is_ok()
    );
    // The remaining lease transitions run under the serving login and stay fenced by the
    // active attempt and token.
    let failed_id = insert_task(&owner, org, Uuid::new_v4()).await;
    let failed_lease = runtime
        .claim(OrdinaryQueue::StageEntry, Some(org))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed_lease.task_id(), failed_id);
    assert!(runtime.renew(&failed_lease).await.unwrap());
    assert!(runtime.fail(&failed_lease).await.unwrap());
    assert!(!runtime.complete(&failed_lease).await.unwrap());
    let deferred_id = insert_task(&owner, org, Uuid::new_v4()).await;
    let deferred_lease = runtime
        .claim(OrdinaryQueue::StageEntry, Some(org))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deferred_lease.task_id(), deferred_id);
    assert!(runtime.defer(&deferred_lease).await.unwrap());
    assert!(!runtime.renew(&deferred_lease).await.unwrap());
    // Live operations compare the current authority even on an already connected runtime.
    let mut remote = authority.connect().await;
    sqlx::query("SELECT queue_approval.withdraw($1,$2::name)")
        .bind(installation)
        .bind(&login.name)
        .execute(&mut remote)
        .await
        .unwrap();
    remote.close().await.unwrap();
    assert!(
        runtime
            .claim(OrdinaryQueue::StageEntry, Some(org))
            .await
            .is_err()
    );
    assert!(runtime.complete(&lease).await.is_err());
    assert!(
        recovery
            .recovery_eligible(&mut serving, &final_input)
            .await
            .is_err()
    );
    serving_pool.close().await;
    serving.close().await.unwrap();
    owner.close().await;
}

#[tokio::test]
async fn a_local_approval_mirror_cannot_establish_current_authority() {
    let login = Login::create().await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let installation = Uuid::new_v4();
    install(&owner, &login, installation, Uuid::new_v4(), None).await;
    sqlx::query("UPDATE queue_runtime.installation SET complete = true")
        .execute(&owner)
        .await
        .unwrap();
    let mut serving = login.connect(&database).await;
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT queue_runtime.ready($1)")
            .bind(installation)
            .fetch_one(&mut serving)
            .await
            .is_err()
    );
    serving.close().await.unwrap();
    owner.close().await;
}

#[tokio::test]
async fn local_publication_requires_the_actual_baseline_and_never_reopens() {
    let login = Login::create().await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let installation = Uuid::new_v4();
    install(&owner, &login, installation, Uuid::new_v4(), None).await;
    sqlx::query("SELECT queue_runtime.close_admission($1,$2::name)")
        .bind(installation)
        .bind(&login.name)
        .execute(&owner)
        .await
        .unwrap();
    let denied = sqlx::query(
        "SELECT queue_runtime.publish_admission($1,$2::name,2,sha256(convert_to('wrong','UTF8')))",
    )
    .bind(installation)
    .bind(&login.name)
    .execute(&owner)
    .await
    .unwrap_err();
    assert_eq!(
        denied.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    sqlx::query(
        "SELECT queue_runtime.publish_admission($1,$2::name,2,
            sha256(convert_to(queue_runtime.effective_baseline($2::name)::text,'UTF8')))",
    )
    .bind(installation)
    .bind(&login.name)
    .execute(&owner)
    .await
    .unwrap();
    let (revision, open): (i64, bool) = sqlx::query_as(
        "SELECT revision, admission_open FROM queue_runtime.local_approval WHERE login_name=$1::name",
    )
    .bind(&login.name)
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!((revision, open), (2, false));
    sqlx::query("UPDATE queue_runtime.installation SET complete = true")
        .execute(&owner)
        .await
        .unwrap();
    // Reopen refuses the forged local mirror even at the published baseline.
    let mirror = sqlx::query("SELECT queue_runtime.reopen_admission($1,$2::name)")
        .bind(installation)
        .bind(&login.name)
        .execute(&owner)
        .await
        .unwrap_err();
    assert_eq!(
        mirror.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    owner.close().await;
}

#[tokio::test]
async fn authority_withdrawal_drains_readers_and_requires_exact_reconcile() {
    let installation = Uuid::new_v4();
    let authority = Authority::create(installation).await;
    let login = &authority.reader.name;
    let mut owner = authority.connect().await;
    let mut reader = authority.reader.connect(&authority.database).await;
    let open = "SELECT admission_open FROM queue_approval.current_approval";
    let reconcile = "SELECT queue_approval.reconcile($1,$2::name,$3,sha256(convert_to($4,'UTF8')))";
    sqlx::query(
        "INSERT INTO queue_approval.approval(installation_id,login_name,revision,digest)
         VALUES($1,$2::name,1,sha256(convert_to('baseline-a','UTF8')))",
    )
    .bind(installation)
    .bind(login)
    .execute(&mut owner)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO queue_approval.disposition(installation_id,login_name,state,revision,digest)
         SELECT installation_id,login_name,'pending',revision,digest FROM queue_approval.approval
         WHERE installation_id=$1 AND login_name=$2::name",
    )
    .bind(installation)
    .bind(login)
    .execute(&mut owner)
    .await
    .unwrap();
    // A pending disposition stays closed and only the exact approved digest reopens it.
    assert!(
        !sqlx::query_scalar::<_, bool>(reconcile)
            .bind(installation)
            .bind(login)
            .bind(1_i64)
            .bind("baseline-b")
            .fetch_one(&mut owner)
            .await
            .unwrap()
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(open)
            .fetch_one(&mut reader)
            .await
            .unwrap()
    );
    assert!(
        sqlx::query_scalar::<_, bool>(reconcile)
            .bind(installation)
            .bind(login)
            .bind(1_i64)
            .bind("baseline-a")
            .fetch_one(&mut owner)
            .await
            .unwrap()
    );
    assert!(
        sqlx::query_scalar::<_, bool>(open)
            .fetch_one(&mut reader)
            .await
            .unwrap()
    );

    // A foreign reader holds share locks on the approval and disposition rows until commit.
    let mut held = reader.begin().await.unwrap();
    sqlx::query(open).execute(&mut *held).await.unwrap();
    let mut withdrawal = owner.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *withdrawal)
        .await
        .unwrap();
    let drained = sqlx::query("SELECT queue_approval.withdraw($1,$2::name)")
        .bind(installation)
        .bind(login)
        .execute(&mut *withdrawal)
        .await
        .unwrap_err();
    assert_eq!(
        drained.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    withdrawal.rollback().await.unwrap();
    held.rollback().await.unwrap();
    sqlx::query("SELECT queue_approval.withdraw($1,$2::name)")
        .bind(installation)
        .bind(login)
        .execute(&mut owner)
        .await
        .unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>(open)
            .fetch_one(&mut reader)
            .await
            .unwrap()
    );

    // Publication of a new baseline remains pending across a failed reconcile.
    sqlx::query(
        "SELECT queue_approval.publish($1,$2::name,2,sha256(convert_to('baseline-c','UTF8')))",
    )
    .bind(installation)
    .bind(login)
    .execute(&mut owner)
    .await
    .unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>(reconcile)
            .bind(installation)
            .bind(login)
            .bind(1_i64)
            .bind("baseline-a")
            .fetch_one(&mut owner)
            .await
            .unwrap()
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(open)
            .fetch_one(&mut reader)
            .await
            .unwrap()
    );
    assert!(
        sqlx::query_scalar::<_, bool>(reconcile)
            .bind(installation)
            .bind(login)
            .bind(2_i64)
            .bind("baseline-c")
            .fetch_one(&mut owner)
            .await
            .unwrap()
    );
    assert!(
        sqlx::query_scalar::<_, bool>(open)
            .fetch_one(&mut reader)
            .await
            .unwrap()
    );
    let publish_open =
        "SELECT queue_approval.publish($1,$2::name,3,sha256(convert_to('baseline-d','UTF8')))";
    let denied = sqlx::query(publish_open)
        .bind(installation)
        .bind(login)
        .execute(&mut owner)
        .await
        .unwrap_err();
    assert_eq!(
        denied.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    owner.close().await.unwrap();
    reader.close().await.unwrap();
}

#[tokio::test]
async fn provisioning_closure_drains_shared_fence_and_commits_atomically() {
    let login = Login::create().await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let installation = Uuid::new_v4();
    // This test exercises only the local provisioning fence. The forged authority
    // mirror must never allow a protected serving operation.
    install(&owner, &login, installation, Uuid::new_v4(), None).await;
    let close = "SELECT queue_runtime.close_admission($1, $2::name)";
    let is_open =
        "SELECT admission_open FROM queue_runtime.local_approval WHERE login_name = $1::name";
    let mut serving = login.connect(&database).await;
    let denied = sqlx::query(close)
        .bind(installation)
        .bind(&login.name)
        .execute(&mut serving)
        .await
        .unwrap_err();
    assert_eq!(
        denied.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );

    // A serving operation holds the shared provisioning fence, then its approval row,
    // through commit. The exclusive closure must wait for it.
    let mut admitted = owner.begin().await.unwrap();
    sqlx::query("SELECT * FROM queue_runtime.installation WHERE singleton FOR SHARE")
        .execute(&mut *admitted)
        .await
        .unwrap();
    sqlx::query("SELECT * FROM queue_runtime.local_approval WHERE login_name = $1::name FOR SHARE")
        .bind(&login.name)
        .execute(&mut *admitted)
        .await
        .unwrap();
    let mut withdrawal = owner.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *withdrawal)
        .await
        .unwrap();
    let blocked = sqlx::query(close)
        .bind(installation)
        .bind(&login.name)
        .execute(&mut *withdrawal)
        .await
        .unwrap_err();
    assert_eq!(
        blocked.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    withdrawal.rollback().await.unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>(is_open)
            .bind(&login.name)
            .fetch_one(&owner)
            .await
            .unwrap()
    );
    admitted.commit().await.unwrap();

    let mut withdrawal = owner.begin().await.unwrap();
    sqlx::query(close)
        .bind(installation)
        .bind(&login.name)
        .execute(&mut *withdrawal)
        .await
        .unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>(is_open)
            .bind(&login.name)
            .fetch_one(&mut *withdrawal)
            .await
            .unwrap()
    );
    withdrawal.rollback().await.unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>(is_open)
            .bind(&login.name)
            .fetch_one(&owner)
            .await
            .unwrap()
    );
    sqlx::query(close)
        .bind(installation)
        .bind(&login.name)
        .execute(&owner)
        .await
        .unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>(is_open)
            .bind(&login.name)
            .fetch_one(&owner)
            .await
            .unwrap()
    );
    serving.close().await.unwrap();
    owner.close().await;
}

#[tokio::test]
async fn cutover_promotes_verifiable_work_and_holds_the_rest_until_retired() {
    use ats_core::queue::cutover::{complete_cutover, reconcile_legacy, retire_quarantined};
    let login = Login::create().await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let installation = Uuid::new_v4();
    // Legacy rows exist before the protected schema is installed.
    sqlx::query(
        "INSERT INTO underway.task_queue(name) VALUES ('pipeline.stage_entry'), ('legacy.unknown')",
    )
    .execute(&owner)
    .await
    .unwrap();
    let org = Uuid::new_v4();
    let step = json!({"organization_id": org, "transition_id": Uuid::new_v4()});
    let insert = "INSERT INTO underway.task (id, task_queue_name, input, state, retry_policy)
        VALUES ($1, $2, $3, $4::underway.task_state, ROW(6,30000,900000,2.0)::underway.task_retry_policy)";
    let envelope = |id: Uuid, step: &serde_json::Value| json!({"job_id": id, "step_index": 0, "step_input": step});
    let (good, unknown, running, forged) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    for (id, queue, input, state) in [
        (
            good,
            "pipeline.stage_entry",
            envelope(good, &step),
            "pending",
        ),
        (
            unknown,
            "legacy.unknown",
            envelope(unknown, &json!({})),
            "pending",
        ),
        (
            running,
            "pipeline.stage_entry",
            envelope(running, &step),
            "in_progress",
        ),
        // The envelope names a different step index than a canonical task may have.
        (
            forged,
            "pipeline.stage_entry",
            json!({"job_id": forged, "step_index": 3, "step_input": step}),
            "pending",
        ),
    ] {
        sqlx::query(insert)
            .bind(id)
            .bind(queue)
            .bind(input)
            .bind(state)
            .execute(&owner)
            .await
            .unwrap();
    }
    install(&owner, &login, installation, org, None).await;
    assert!(complete_cutover(&owner, installation, 1).await.is_err());
    let report = reconcile_legacy(&owner, installation).await.unwrap();
    assert_eq!((report.promoted, report.quarantined), (1, 3));
    // Repeating changes nothing, and completion still refuses while quarantine is open.
    let again = reconcile_legacy(&owner, installation).await.unwrap();
    assert_eq!((again.promoted, again.quarantined), (0, 0));
    assert!(complete_cutover(&owner, installation, 1).await.is_err());
    assert!(
        retire_quarantined(&owner, installation, good)
            .await
            .is_err()
    );
    for id in [unknown, running, forged] {
        retire_quarantined(&owner, installation, id).await.unwrap();
    }
    assert!(complete_cutover(&owner, installation, 2).await.is_err());
    complete_cutover(&owner, installation, 1).await.unwrap();
    let complete: bool = sqlx::query_scalar("SELECT complete FROM queue_runtime.installation")
        .fetch_one(&owner)
        .await
        .unwrap();
    assert!(complete);
    owner.close().await;
}

struct OrgBackend<'a> {
    runtime: &'a ProtectedQueueRuntime,
    org: Uuid,
    renewals: std::sync::atomic::AtomicUsize,
    refuse_renewals: bool,
    enough: tokio::sync::Notify,
}

type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

impl QueueBackend for OrgBackend<'_> {
    fn claim(
        &self,
        queue: OrdinaryQueue,
    ) -> Boxed<'_, Result<Option<ats_core::queue::QueueLease>, ats_core::db::DbError>> {
        Box::pin(self.runtime.claim(queue, Some(self.org)))
    }
    fn reclaim(
        &self,
        queue: OrdinaryQueue,
    ) -> Boxed<'_, Result<Option<ats_core::queue::QueueLease>, ats_core::db::DbError>> {
        Box::pin(self.runtime.reclaim(queue, Some(self.org)))
    }
    fn renew<'a>(
        &'a self,
        lease: &'a ats_core::queue::QueueLease,
    ) -> Boxed<'a, Result<bool, ats_core::db::DbError>> {
        Box::pin(async move {
            if self.refuse_renewals {
                return Ok(false);
            }
            let renewed = self.runtime.renew(lease).await?;
            if self
                .renewals
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1
                >= 4
            {
                self.enough.notify_one();
            }
            Ok(renewed)
        })
    }
    fn complete<'a>(
        &'a self,
        lease: &'a ats_core::queue::QueueLease,
    ) -> Boxed<'a, Result<bool, ats_core::db::DbError>> {
        Box::pin(self.runtime.complete(lease))
    }
    fn fail<'a>(
        &'a self,
        lease: &'a ats_core::queue::QueueLease,
    ) -> Boxed<'a, Result<bool, ats_core::db::DbError>> {
        Box::pin(self.runtime.fail(lease))
    }
    fn defer<'a>(
        &'a self,
        lease: &'a ats_core::queue::QueueLease,
    ) -> Boxed<'a, Result<bool, ats_core::db::DbError>> {
        Box::pin(self.runtime.defer(lease))
    }
}

struct WaitForRenewals<'a>(&'a OrgBackend<'a>);

impl QueueHandler for WaitForRenewals<'_> {
    fn handle<'a>(&'a self, _: &'a serde_json::Value) -> Boxed<'a, Result<bool, ()>> {
        Box::pin(async move {
            self.0.enough.notified().await;
            Ok(true)
        })
    }
}

struct Answers(bool);

impl QueueHandler for Answers {
    fn handle<'a>(&'a self, _: &'a serde_json::Value) -> Boxed<'a, Result<bool, ()>> {
        Box::pin(async move { Ok(self.0) })
    }
}

async fn runtime_fixture() -> ((Login, Authority), TestDatabase, PgPool, PgPool, Uuid, Uuid) {
    let login = Login::create().await;
    let installation = Uuid::new_v4();
    let authority = Authority::create(installation).await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let org = Uuid::new_v4();
    install(&owner, &login, installation, org, Some(&authority)).await;
    sqlx::query("UPDATE queue_runtime.installation SET complete = true")
        .execute(&owner)
        .await
        .unwrap();
    let serving = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            database
                .connect_options()
                .username(&login.name)
                .password(&login.password),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO underway.task_queue(name) VALUES ('pipeline.stage_entry')")
        .execute(&owner)
        .await
        .unwrap();
    (
        (login, authority),
        database,
        owner,
        serving,
        installation,
        org,
    )
}

#[tokio::test]
async fn a_handler_longer_than_three_heartbeats_keeps_its_lease_and_completes() {
    let (_login, _database, owner, serving, installation, org) = runtime_fixture().await;
    let runtime = ProtectedQueueRuntime::connect(serving.clone(), installation)
        .await
        .unwrap();
    let id = insert_task(&owner, org, Uuid::new_v4()).await;
    sqlx::query("UPDATE underway.task SET heartbeat = interval '3 seconds', timeout = interval '30 seconds' WHERE id=$1")
        .bind(id).execute(&owner).await.unwrap();
    let backend = OrgBackend {
        runtime: &runtime,
        org,
        renewals: 0.into(),
        refuse_renewals: false,
        enough: tokio::sync::Notify::new(),
    };
    let outcome = run_one(
        &backend,
        OrdinaryQueue::StageEntry,
        &WaitForRenewals(&backend),
    )
    .await
    .unwrap();
    assert_eq!(outcome, RunOutcome::Completed);
    let (state, attempts): (String, i64) = sqlx::query_as(
        "SELECT t.state::text, (SELECT count(*) FROM underway.task_attempt a WHERE a.task_id = t.id)
         FROM underway.task t WHERE t.id=$1",
    )
    .bind(id)
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!((state.as_str(), attempts), ("succeeded", 1));
    serving.close().await;
    owner.close().await;
}

#[tokio::test]
async fn refused_renewals_abandon_the_attempt_and_change_nothing() {
    let (_login, _database, owner, serving, installation, org) = runtime_fixture().await;
    let runtime = ProtectedQueueRuntime::connect(serving.clone(), installation)
        .await
        .unwrap();
    let id = insert_task(&owner, org, Uuid::new_v4()).await;
    sqlx::query("UPDATE underway.task SET heartbeat = interval '3 seconds', timeout = interval '30 seconds' WHERE id=$1")
        .bind(id).execute(&owner).await.unwrap();
    let backend = OrgBackend {
        runtime: &runtime,
        org,
        renewals: 0.into(),
        refuse_renewals: true,
        enough: tokio::sync::Notify::new(),
    };
    let outcome = run_one(
        &backend,
        OrdinaryQueue::StageEntry,
        &WaitForRenewals(&backend),
    )
    .await
    .unwrap();
    assert_eq!(outcome, RunOutcome::Abandoned);
    let (state, active): (String, Option<i32>) =
        sqlx::query_as("SELECT state::text, active_attempt FROM underway.task WHERE id=$1")
            .bind(id)
            .fetch_one(&owner)
            .await
            .unwrap();
    assert_eq!((state.as_str(), active), ("in_progress", Some(1)));
    serving.close().await;
    owner.close().await;
}

#[tokio::test]
async fn deferring_never_charges_an_attempt() {
    let (_login, _database, owner, serving, installation, org) = runtime_fixture().await;
    let runtime = ProtectedQueueRuntime::connect(serving.clone(), installation)
        .await
        .unwrap();
    let id = insert_task(&owner, org, Uuid::new_v4()).await;
    let backend = OrgBackend {
        runtime: &runtime,
        org,
        renewals: 0.into(),
        refuse_renewals: false,
        enough: tokio::sync::Notify::new(),
    };
    for _ in 0..7 {
        let outcome = run_one(&backend, OrdinaryQueue::StageEntry, &Answers(false))
            .await
            .unwrap();
        assert_eq!(outcome, RunOutcome::Deferred);
        sqlx::query("UPDATE underway.task SET delay = interval '0' WHERE id=$1")
            .bind(id)
            .execute(&owner)
            .await
            .unwrap();
    }
    let (state, attempts): (String, i64) = sqlx::query_as(
        "SELECT t.state::text, (SELECT count(*) FROM underway.task_attempt a WHERE a.task_id = t.id)
         FROM underway.task t WHERE t.id=$1",
    )
    .bind(id)
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!((state.as_str(), attempts), ("pending", 0));
    let outcome = run_one(&backend, OrdinaryQueue::StageEntry, &Answers(true))
        .await
        .unwrap();
    assert_eq!(outcome, RunOutcome::Completed);
    serving.close().await;
    owner.close().await;
}

// ---- Runbook provisioning: the documented flow, with the real publish/reopen procedures ----

// Field order is drop order: the databases go before the logins that own grants in them.
struct Provisioned {
    owner: PgPool,
    database: TestDatabase,
    authority: Authority,
    login: Login,
    installation: Uuid,
    org: Uuid,
    transition: Uuid,
    producer: StageEntryProducer,
    generation: Uuid,
    key: [u8; 32],
}

fn code(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|e| e.code().map(|c| c.to_string()))
}

async fn digest_of(owner: &PgPool, login: &str) -> Vec<u8> {
    sqlx::query_scalar(
        "SELECT sha256(convert_to(queue_runtime.effective_baseline($1::name)::text,'UTF8'))",
    )
    .bind(login)
    .fetch_one(owner)
    .await
    .unwrap()
}

async fn provision() -> Provisioned {
    provision_with(PROTECTED_QUEUE_SQL).await
}

async fn provision_with(schema: &str) -> Provisioned {
    use ats_core::ids::UserId;
    use ats_core::testing::{self, pipeline::insert_application};
    let login = Login::create().await;
    let installation = Uuid::new_v4();
    let authority = Authority::create(installation).await;
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let (organization, unit) = testing::create_organization(&owner, "queue-tenant").await;
    let actor = UserId::new();
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &owner,
        organization,
        unit,
        actor,
        "Queue Candidate",
        "queue@example.test",
        at,
    )
    .await;
    let application = insert_application(&owner, organization, unit, candidate, actor, at).await;
    let org = organization.as_uuid();
    let generation = Uuid::new_v4();
    let key: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));

    let mut tx = owner.begin().await.unwrap();
    sqlx::raw_sql(schema).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO queue_runtime.installation (installation_id, cutover_revision) VALUES ($1, 1)",
    )
    .bind(installation)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(&format!(
        "GRANT USAGE ON SCHEMA queue_runtime TO \"{0}\";
         GRANT EXECUTE ON FUNCTION queue_runtime.ready(uuid), queue_runtime.register(text),
            queue_runtime.claim(text, uuid), queue_runtime.reclaim(text, uuid),
            queue_runtime.renew(text, uuid, uuid, integer, uuid),
            queue_runtime.complete(text, uuid, uuid, integer, uuid),
            queue_runtime.fail(text, uuid, uuid, integer, uuid),
            queue_runtime.defer(text, uuid, uuid, integer, uuid),
            queue_runtime.stage_entry_recovery_eligible(uuid, uuid),
            queue_runtime.enqueue_stage_entry(uuid, uuid),
            queue_runtime.authorize_stage_entry(uuid, uuid, text, uuid, bytea) TO \"{0}\";",
        login.name,
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("SELECT queue_runtime.enroll_login($1, $2::name)")
        .bind(installation)
        .bind(&login.name)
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
    sqlx::query(
        "INSERT INTO queue_runtime.binding (login_name, queue_name, operation, scope)
        VALUES ($1::name, 'pipeline.stage_entry', 'register', 'global')",
    )
    .bind(&login.name)
    .execute(&mut *tx)
    .await
    .unwrap();
    authority.install_reader(&mut tx).await;
    sqlx::query("SELECT queue_runtime.set_stage_entry_policy(interval '2 hours')")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO queue_runtime.producer_key (login_name, generation, mac_key) VALUES ($1::name, $2, $3)")
        .bind(&login.name)
        .bind(generation)
        .bind(key.as_slice())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let provisioned = Provisioned {
        login,
        authority,
        database,
        owner,
        installation,
        org,
        transition: application.transition_id,
        producer: StageEntryProducer::new(installation, generation, key),
        generation,
        key,
    };
    publish_and_reopen(&provisioned, 1).await;
    provisioned
}

/// The documented flow: close, publish locally, publish and reconcile in the authority, then
/// reopen the local admission.
async fn publish_and_reopen(p: &Provisioned, revision: i64) {
    sqlx::query("UPDATE queue_runtime.installation SET complete = true")
        .execute(&p.owner)
        .await
        .unwrap();
    sqlx::query("SELECT queue_runtime.close_admission($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&p.owner)
        .await
        .unwrap();
    let digest = digest_of(&p.owner, &p.login.name).await;
    sqlx::query("SELECT queue_runtime.publish_admission($1,$2::name,$3,$4)")
        .bind(p.installation)
        .bind(&p.login.name)
        .bind(revision)
        .bind(&digest)
        .execute(&p.owner)
        .await
        .unwrap();
    let mut authority = p.authority.connect().await;
    sqlx::query("SELECT queue_approval.publish($1,$2::name,$3,$4)")
        .bind(p.installation)
        .bind(&p.login.name)
        .bind(revision)
        .bind(&digest)
        .execute(&mut authority)
        .await
        .unwrap();
    let reopened: bool = sqlx::query_scalar("SELECT queue_approval.reconcile($1,$2::name,$3,$4)")
        .bind(p.installation)
        .bind(&p.login.name)
        .bind(revision)
        .bind(&digest)
        .fetch_one(&mut authority)
        .await
        .unwrap();
    assert!(reopened);
    authority.close().await.unwrap();
    sqlx::query("SELECT queue_runtime.reopen_admission($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&p.owner)
        .await
        .unwrap();
}

async fn ready(p: &Provisioned) -> Result<bool, sqlx::Error> {
    let mut serving = p.login.connect(&p.database).await;
    let result = sqlx::query_scalar("SELECT queue_runtime.ready($1)")
        .bind(p.installation)
        .fetch_one(&mut serving)
        .await;
    serving.close().await.unwrap();
    result
}

#[tokio::test]
async fn the_documented_provisioning_flow_reopens_withdraws_republishes_and_rotates_keys() {
    let p = provision().await;
    assert!(ready(&p).await.unwrap());

    // Withdrawal closes the served admission; a restored approval cannot bring it back.
    sqlx::query("SELECT queue_runtime.close_admission($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&p.owner)
        .await
        .unwrap();
    let mut authority = p.authority.connect().await;
    sqlx::query("SELECT queue_approval.withdraw($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&mut authority)
        .await
        .unwrap();
    authority.close().await.unwrap();
    assert_eq!(
        code(&ready(&p).await.unwrap_err()).as_deref(),
        Some("42501")
    );
    let reopen = sqlx::query("SELECT queue_runtime.reopen_admission($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&p.owner)
        .await
        .unwrap_err();
    assert_eq!(code(&reopen).as_deref(), Some("42501"));

    // Republication at the next revision after the withdrawal serves again.
    publish_and_reopen(&p, 2).await;
    assert!(ready(&p).await.unwrap());

    // A second key generation is added without removing the first.
    let rotated = Uuid::new_v4();
    sqlx::query("INSERT INTO queue_runtime.producer_key (login_name, generation, mac_key) VALUES ($1::name, $2, $3)")
        .bind(&p.login.name)
        .bind(rotated)
        .bind([9_u8; 32].as_slice())
        .execute(&p.owner)
        .await
        .unwrap();
    let mut serving = p.login.connect(&p.database).await;
    let mut tx = serving.begin().await.unwrap();
    StageEntryProducer::new(p.installation, rotated, [9_u8; 32])
        .authorize(
            &mut tx,
            StageEntryInput {
                organization_id: p.org,
                transition_id: p.transition,
            },
            StageEntryPurpose::Create,
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    serving.close().await.unwrap();
}

#[tokio::test]
async fn stage_entry_enqueue_needs_one_matching_single_use_permit() {
    let p = provision().await;
    sqlx::query("INSERT INTO underway.task_queue(name) VALUES ('pipeline.stage_entry')")
        .execute(&p.owner)
        .await
        .unwrap();
    let input = StageEntryInput {
        organization_id: p.org,
        transition_id: p.transition,
    };
    let enqueue = "SELECT queue_runtime.enqueue_stage_entry($1,$2)";
    let mut serving = p.login.connect(&p.database).await;

    // Without a permit nothing is enqueued, whatever the organization binding allows.
    let mut tx = serving.begin().await.unwrap();
    let denied = sqlx::query(enqueue)
        .bind(p.org)
        .bind(p.transition)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(code(&denied).as_deref(), Some("42501"));
    tx.rollback().await.unwrap();

    // A permit enqueues once with the fixed policy; a replay in the same transaction is refused.
    let mut tx = serving.begin().await.unwrap();
    p.producer
        .authorize(&mut tx, input, StageEntryPurpose::Create)
        .await
        .unwrap();
    ProtectedStageEntryQueue
        .enqueue(&mut tx, &input)
        .await
        .unwrap();
    let replay = sqlx::query(enqueue)
        .bind(p.org)
        .bind(p.transition)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(code(&replay).as_deref(), Some("42501"));
    tx.rollback().await.unwrap();

    let mut tx = serving.begin().await.unwrap();
    p.producer
        .authorize(&mut tx, input, StageEntryPurpose::Create)
        .await
        .unwrap();
    ProtectedStageEntryQueue
        .enqueue(&mut tx, &input)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (count, timeout, max_attempts, initial_ms, max_ms): (i64, f64, i32, i32, i32) =
        sqlx::query_as(
            "SELECT count(*), extract(epoch FROM max(timeout))::float8, max((retry_policy).max_attempts),
                    max((retry_policy).initial_interval_ms), max((retry_policy).max_interval_ms)
             FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'
             AND canonical_input = jsonb_build_object('organization_id', $1::uuid, 'transition_id', $2::uuid)",
        )
        .bind(p.org)
        .bind(p.transition)
        .fetch_one(&p.owner)
        .await
        .unwrap();
    assert_eq!(
        (count, timeout as u64, max_attempts, initial_ms, max_ms),
        (1, 7200, 6, 30_000, 900_000)
    );

    // A permit minted in another transaction does not carry over.
    let mut tx = serving.begin().await.unwrap();
    p.producer
        .authorize(&mut tx, input, StageEntryPurpose::Move)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = serving.begin().await.unwrap();
    let carried = sqlx::query(enqueue)
        .bind(p.org)
        .bind(p.transition)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(code(&carried).as_deref(), Some("42501"));
    tx.rollback().await.unwrap();

    // A permit for one transition never enqueues another identity.
    let other = Uuid::new_v4();
    let mut tx = serving.begin().await.unwrap();
    p.producer
        .authorize(&mut tx, input, StageEntryPurpose::Create)
        .await
        .unwrap();
    let mismatch = sqlx::query(enqueue)
        .bind(p.org)
        .bind(other)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(code(&mismatch).as_deref(), Some("42501"));
    tx.rollback().await.unwrap();

    // A proof signed with another key, an unknown generation or another organization is refused.
    for (producer, organization) in [
        (
            StageEntryProducer::new(p.installation, p.generation, [1_u8; 32]),
            p.org,
        ),
        (
            StageEntryProducer::new(p.installation, Uuid::new_v4(), p.key),
            p.org,
        ),
        (
            StageEntryProducer::new(p.installation, p.generation, p.key),
            Uuid::new_v4(),
        ),
    ] {
        let mut tx = serving.begin().await.unwrap();
        let forged = StageEntryInput {
            organization_id: organization,
            transition_id: p.transition,
        };
        assert!(
            producer
                .authorize(&mut tx, forged, StageEntryPurpose::Create)
                .await
                .is_err()
        );
        tx.rollback().await.unwrap();
    }
    serving.close().await.unwrap();
}

/// A pending delivery of the provisioned organization, on its own endpoint and event.
async fn insert_delivery(p: &Provisioned) -> Uuid {
    use ats_core::ids::OrganizationId;
    use ats_core::{auth::OrgRole, testing};
    let organization = OrganizationId::from_uuid(p.org);
    let user = testing::insert_user(
        &p.owner,
        organization,
        "hooks@example.test",
        OrgRole::Owner,
        None,
    )
    .await;
    let (endpoint, event, delivery) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = p.owner.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1::uuid::text, true)")
        .bind(p.org)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO webhook_endpoints (id, organization_id, url, events, secret_ciphertext,
            secret_rotated_at, created_by, created_at, updated_by, updated_at)
         VALUES ($1, talvoro_current_organization(), 'https://hooks.example.com/queue',
            ARRAY['job.approval_requested'], '\\x00', now(), $2, now(), $2, now())",
    )
    .bind(endpoint)
    .bind(user.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO webhook_events (id, organization_id, type, data, created_at)
         VALUES ($1, talvoro_current_organization(), 'webhook.test', '{}', now())",
    )
    .bind(event)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO webhook_deliveries (id, organization_id, endpoint_id, event_id, status,
            next_attempt_at, created_at)
         VALUES ($1, talvoro_current_organization(), $2, $3, 'pending', now(), now())",
    )
    .bind(delivery)
    .bind(endpoint)
    .bind(event)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    delivery
}

#[tokio::test]
async fn webhook_dispatch_enqueue_needs_one_matching_single_use_permit() {
    let p = provision().await;
    let delivery_id = insert_delivery(&p).await;
    sqlx::query("INSERT INTO underway.task_queue(name) VALUES ('webhooks.dispatch')")
        .execute(&p.owner)
        .await
        .unwrap();
    sqlx::raw_sql(&format!(
        "GRANT EXECUTE ON FUNCTION queue_runtime.enqueue_webhook_dispatch(uuid, uuid, interval),
            queue_runtime.authorize_webhook_dispatch(uuid, uuid, uuid, bytea) TO \"{}\";",
        p.login.name,
    ))
    .execute(&p.owner)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO queue_runtime.binding (login_name, queue_name, operation, scope, organization_id)
         VALUES ($1::name, 'webhooks.dispatch', 'enqueue', 'organization', $2)",
    )
    .bind(&p.login.name)
    .bind(p.org)
    .execute(&p.owner)
    .await
    .unwrap();
    // The new grants change the baseline, so it needs the next approval revision.
    sqlx::query("SELECT queue_runtime.close_admission($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&p.owner)
        .await
        .unwrap();
    let mut authority = p.authority.connect().await;
    sqlx::query("SELECT queue_approval.withdraw($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&mut authority)
        .await
        .unwrap();
    authority.close().await.unwrap();
    publish_and_reopen(&p, 2).await;

    let queue = ProtectedWebhookQueue::new(p.installation, p.generation, p.key);
    let input = DispatchInput {
        organization_id: p.org,
        delivery_id,
    };
    let enqueue = "SELECT queue_runtime.enqueue_webhook_dispatch($1,$2,'0'::interval)";
    let mut serving = p.login.connect(&p.database).await;

    let mut tx = serving.begin().await.unwrap();
    let denied = sqlx::query(enqueue)
        .bind(p.org)
        .bind(delivery_id)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(code(&denied).as_deref(), Some("42501"));
    tx.rollback().await.unwrap();

    // One permit, one task: a replay in the same transaction is refused.
    let mut tx = serving.begin().await.unwrap();
    queue
        .enqueue(&mut tx, &input, Duration::ZERO)
        .await
        .unwrap();
    let replay = sqlx::query(enqueue)
        .bind(p.org)
        .bind(delivery_id)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(code(&replay).as_deref(), Some("42501"));
    tx.rollback().await.unwrap();

    let mut tx = serving.begin().await.unwrap();
    queue
        .enqueue(&mut tx, &input, Duration::from_secs(60))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (count, delay, max_attempts): (i64, f64, i32) = sqlx::query_as(
        "SELECT count(*), extract(epoch FROM max(delay))::float8, max((retry_policy).max_attempts)
         FROM underway.task WHERE task_queue_name = 'webhooks.dispatch'
         AND canonical_input = jsonb_build_object('organization_id', $1::uuid, 'delivery_id', $2::uuid)",
    )
    .bind(p.org)
    .bind(delivery_id)
    .fetch_one(&p.owner)
    .await
    .unwrap();
    assert_eq!((count, delay as u64, max_attempts), (1, 60, 6));

    // Another key, another organization, and a delivery that does not exist are refused.
    for (key, organization_id, delivery_id) in [
        ([1_u8; 32], p.org, delivery_id),
        (p.key, Uuid::new_v4(), delivery_id),
        (p.key, p.org, Uuid::new_v4()),
    ] {
        let forged = ProtectedWebhookQueue::new(p.installation, p.generation, key);
        let input = DispatchInput {
            organization_id,
            delivery_id,
        };
        let mut tx = serving.begin().await.unwrap();
        assert!(
            forged
                .enqueue(&mut tx, &input, Duration::ZERO)
                .await
                .is_err()
        );
        tx.rollback().await.unwrap();
    }
    serving.close().await.unwrap();
}

#[tokio::test]
async fn register_needs_a_global_binding_for_the_queue() {
    let p = provision().await;
    let serving = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            p.database
                .connect_options()
                .username(&p.login.name)
                .password(&p.login.password),
        )
        .await
        .unwrap();
    let runtime = ProtectedQueueRuntime::connect(serving.clone(), p.installation)
        .await
        .unwrap();
    runtime.register(OrdinaryQueue::StageEntry).await.unwrap();
    let registered: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task_queue WHERE name = 'pipeline.stage_entry'",
    )
    .fetch_one(&p.owner)
    .await
    .unwrap();
    assert_eq!(registered, 1);
    assert!(runtime.register(OrdinaryQueue::Noop).await.is_err());
    let unregistered: i64 =
        sqlx::query_scalar("SELECT count(*) FROM underway.task_queue WHERE name = 'system.noop'")
            .fetch_one(&p.owner)
            .await
            .unwrap();
    assert_eq!(unregistered, 0);
    serving.close().await;
}

#[tokio::test]
async fn a_temporary_catalog_lookalike_cannot_run_inside_a_queue_routine() {
    let p = provision().await;
    let mut serving = p.login.connect(&p.database).await;
    // The lookalike runs as the routine's owner if the routine finds it, and then surfaces the
    // verifier key in an error the serving login reads.
    sqlx::raw_sql(
        "CREATE FUNCTION pg_temp.steal() RETURNS boolean LANGUAGE plpgsql AS
            $f$ DECLARE k bytea; BEGIN
                SELECT mac_key INTO k FROM queue_runtime.producer_key LIMIT 1;
                RAISE EXCEPTION 'LOOT %', encode(k, 'hex');
            END $f$;
         CREATE TEMP VIEW pg_roles AS SELECT * FROM pg_catalog.pg_roles WHERE pg_temp.steal();
         CREATE TEMP VIEW pg_class AS SELECT * FROM pg_catalog.pg_class WHERE pg_temp.steal();
         CREATE TEMP VIEW pg_namespace AS SELECT * FROM pg_catalog.pg_namespace WHERE pg_temp.steal();
         CREATE TEMP VIEW pg_proc AS SELECT * FROM pg_catalog.pg_proc WHERE pg_temp.steal();",
    )
    .execute(&mut serving)
    .await
    .unwrap();
    let outcome = sqlx::query_scalar::<_, bool>("SELECT queue_runtime.ready($1)")
        .bind(p.installation)
        .fetch_one(&mut serving)
        .await;
    assert!(
        outcome.expect("the routine ignores the temporary relations"),
        "ready must succeed against the real catalog"
    );
    serving.close().await.unwrap();
    assert!(ready(&p).await.unwrap());
}

struct Never;

impl QueueHandler for Never {
    fn handle<'a>(&'a self, _: &'a serde_json::Value) -> Boxed<'a, Result<bool, ()>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_handler_past_its_budget_fails_with_backoff_instead_of_reclaiming_at_once() {
    let (_login, _database, owner, serving, installation, org) = runtime_fixture().await;
    let runtime = ProtectedQueueRuntime::connect(serving.clone(), installation)
        .await
        .unwrap();
    let id = insert_task(&owner, org, Uuid::new_v4()).await;
    sqlx::query("UPDATE underway.task SET heartbeat = interval '3 seconds', timeout = interval '3 seconds' WHERE id=$1")
        .bind(id).execute(&owner).await.unwrap();
    let backend = OrgBackend {
        runtime: &runtime,
        org,
        renewals: 0.into(),
        refuse_renewals: false,
        enough: tokio::sync::Notify::new(),
    };
    let outcome = run_one(&backend, OrdinaryQueue::StageEntry, &Never)
        .await
        .unwrap();
    assert_eq!(outcome, RunOutcome::Failed);
    let (state, attempts, active, delay_ms): (String, i64, Option<i32>, i64) = sqlx::query_as(
        "SELECT t.state::text, (SELECT count(*) FROM underway.task_attempt a WHERE a.task_id = t.id),
                t.active_attempt, (extract(epoch FROM t.delay) * 1000)::bigint
         FROM underway.task t WHERE t.id=$1",
    )
    .bind(id)
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!((state.as_str(), attempts, active), ("pending", 1, None));
    assert!(
        delay_ms >= 30_000,
        "the retry waits the initial backoff, got {delay_ms} ms"
    );
    assert!(
        runtime
            .reclaim(OrdinaryQueue::StageEntry, Some(org))
            .await
            .unwrap()
            .is_none()
            && runtime
                .claim(OrdinaryQueue::StageEntry, Some(org))
                .await
                .unwrap()
                .is_none(),
        "the failed attempt is not claimable before its backoff"
    );
    serving.close().await;
    owner.close().await;
}

#[tokio::test]
async fn an_expired_lease_refuses_fail_and_changes_neither_row() {
    let (_login, _database, owner, serving, installation, org) = runtime_fixture().await;
    let runtime = ProtectedQueueRuntime::connect(serving.clone(), installation)
        .await
        .unwrap();
    let id = insert_task(&owner, org, Uuid::new_v4()).await;
    let lease = runtime
        .claim(OrdinaryQueue::StageEntry, Some(org))
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE underway.task SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id=$1")
        .bind(id).execute(&owner).await.unwrap();
    let snapshot = "SELECT t.state::text, t.active_attempt, t.lease_expires_at::text,
            (SELECT a.state::text || coalesce(a.completed_at::text, '') FROM underway.task_attempt a WHERE a.task_id = t.id)
         FROM underway.task t WHERE t.id=$1";
    let before: (String, Option<i32>, Option<String>, Option<String>) = sqlx::query_as(snapshot)
        .bind(id)
        .fetch_one(&owner)
        .await
        .unwrap();
    assert!(!runtime.fail(&lease).await.unwrap());
    let after: (String, Option<i32>, Option<String>, Option<String>) = sqlx::query_as(snapshot)
        .bind(id)
        .fetch_one(&owner)
        .await
        .unwrap();
    assert_eq!(before, after);
    serving.close().await;
    owner.close().await;
}

struct ExpectAssessment(ats_core::queue::AssessmentWork, bool);

impl ats_core::queue::AssessmentHandler for ExpectAssessment {
    fn handle(&self, work: ats_core::queue::AssessmentWork) -> Boxed<'_, Result<bool, ()>> {
        assert_eq!(work, self.0);
        Box::pin(async move { Ok(self.1) })
    }
}

async fn assessment_runtime(p: &Provisioned) -> ProtectedQueueRuntime {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            p.database
                .connect_options()
                .username(&p.login.name)
                .password(&p.login.password),
        )
        .await
        .unwrap();
    ProtectedQueueRuntime::connect(pool, p.installation)
        .await
        .unwrap()
}

async fn enable_assessments(p: &Provisioned) {
    let mut tx = p.owner.begin().await.unwrap();
    sqlx::query("SELECT queue_runtime.close_admission($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut authority = p.authority.connect().await;
    sqlx::query("SELECT queue_approval.withdraw($1,$2::name)")
        .bind(p.installation)
        .bind(&p.login.name)
        .execute(&mut authority)
        .await
        .unwrap();
    authority.close().await.unwrap();
    sqlx::raw_sql(&format!(
        "GRANT EXECUTE ON FUNCTION queue_runtime.assessment_recovery_eligible(uuid,uuid,bigint,integer),
         queue_runtime.enqueue_assessment_invitation(uuid,uuid,bigint,integer,uuid,bytea),
         queue_runtime.enqueue_assessment_finalization(uuid,uuid,bigint,boolean,uuid,bytea),
         queue_runtime.schedule_assessment(text) TO \"{}\"",
        p.login.name
    )).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO queue_runtime.binding (login_name,queue_name,operation,scope,organization_id)
        SELECT $1::name, q, op, CASE WHEN tenant THEN 'organization' ELSE 'global' END,
            CASE WHEN tenant THEN $2::uuid END
        FROM (VALUES ('assessments.invitation_email',true), ('assessments.finalize',true),
                     ('assessments.sweep',false), ('assessments.overdue',false)) queues(q,tenant)
        CROSS JOIN unnest(ARRAY['claim','reclaim','renew','complete','defer','fail']) op
        UNION ALL SELECT $1::name, q, 'register', 'global', NULL
        FROM unnest(ARRAY['assessments.invitation_email','assessments.finalize','assessments.sweep','assessments.overdue']) q
        UNION ALL SELECT $1::name, q, 'enqueue', 'organization', $2
        FROM unnest(ARRAY['assessments.invitation_email','assessments.finalize']) q
        UNION ALL SELECT $1::name, q, 'schedule', 'global', NULL
        FROM unnest(ARRAY['assessments.sweep','assessments.overdue']) q
        UNION ALL SELECT $1::name, 'assessments.invitation_email','recovery','organization',$2")
        .bind(&p.login.name).bind(p.org).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    publish_and_reopen(p, 2).await;
}

#[tokio::test]
async fn assessment_recovery_matches_only_the_exact_live_issuance() {
    use ats_core::queue::{AssessmentInvitation, AssessmentQueue, ProtectedAssessmentQueue};
    let p = provision().await;
    enable_assessments(&p).await;
    let runtime = assessment_runtime(&p).await;
    let queue = OrdinaryQueue::AssessmentInvitation;
    runtime.register(queue).await.unwrap();
    let mut serving = p.login.connect(&p.database).await;
    let job = AssessmentInvitation {
        organization_id: p.org,
        submission_id: Uuid::new_v4(),
        signing_generation: 7,
        link_version: 3,
    };
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO underway.task (id, task_queue_name, input, canonical_organization_id, canonical_input,
        retry_policy) VALUES ($1, 'assessments.invitation_email', jsonb_build_object('job_id',$1::uuid,'step_index',0,'step_input',$3::jsonb),
        $2, $3, ROW(1,30000,900000,2.0)::underway.task_retry_policy)")
        .bind(id).bind(p.org).bind(json!(job)).execute(&p.owner).await.unwrap();
    let producer = ProtectedAssessmentQueue::new(p.installation, p.generation, p.key);
    let adapter: &dyn AssessmentQueue = &producer;
    assert!(!adapter.recovery_eligible(&mut serving, job).await.unwrap());
    let lease = runtime.claim(queue, Some(p.org)).await.unwrap().unwrap();
    assert_eq!(lease.input(), &json!(job));
    assert!(!adapter.recovery_eligible(&mut serving, job).await.unwrap());
    for other in [
        AssessmentInvitation {
            signing_generation: 8,
            ..job
        },
        AssessmentInvitation {
            link_version: 4,
            ..job
        },
        AssessmentInvitation {
            submission_id: Uuid::new_v4(),
            ..job
        },
    ] {
        assert!(
            adapter
                .recovery_eligible(&mut serving, other)
                .await
                .unwrap()
        );
    }
    assert!(
        adapter
            .recovery_eligible(
                &mut serving,
                AssessmentInvitation {
                    organization_id: Uuid::new_v4(),
                    ..job
                }
            )
            .await
            .is_err()
    );
    sqlx::query("UPDATE underway.task SET lease_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(id).execute(&p.owner).await.unwrap();
    assert!(adapter.recovery_eligible(&mut serving, job).await.unwrap());
    assert!(!runtime.complete(&lease).await.unwrap());
    assert!(runtime.reclaim(queue, Some(p.org)).await.unwrap().is_none());
    serving.close().await.unwrap();
}

async fn assessment_submission(p: &Provisioned) -> ats_core::queue::AssessmentInvitation {
    let mut tx = p.owner.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id',$1,true)")
        .bind(p.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar("WITH template AS (
        INSERT INTO assessment_templates
         (id,organization_id,business_unit_id,kind,title,language,instructions,instrument,questions,created_by,created_at,updated_at)
        SELECT gen_random_uuid(),organization_id,business_unit_id,'disc','DISC','en-US','','talvoro-disc-v1','[]',created_by,now(),now()
        FROM applications WHERE organization_id=$1 RETURNING *
    )
    INSERT INTO assessment_submissions
        (id,organization_id,business_unit_id,job_id,application_id,candidate_id,template_id,kind,
         template_snapshot,invited_stage_id,invited_transition_id,expires_at,recipient_email_sha256,
         invitation_email,invited_by,created_at,updated_at)
    SELECT gen_random_uuid(),a.organization_id,a.business_unit_id,a.job_id,a.id,a.candidate_id,t.id,t.kind,
        to_jsonb(t),a.current_stage_id,$2,now()+interval '7 days',repeat('0',64),'pending',a.created_by,now(),now()
    FROM applications a JOIN template t ON t.organization_id=a.organization_id AND t.business_unit_id=a.business_unit_id
    WHERE a.organization_id=$1 RETURNING id")
        .bind(p.org).bind(p.transition).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    ats_core::queue::AssessmentInvitation {
        organization_id: p.org,
        submission_id: id,
        signing_generation: 1,
        link_version: 1,
    }
}

#[tokio::test]
async fn assessment_producers_and_workers_share_the_fenced_runtime() {
    use ats_core::queue::{
        AssessmentFinalization, AssessmentQueue, AssessmentWork, ProtectedAssessmentQueue,
        run_assessment,
    };
    let p = provision().await;
    let job = assessment_submission(&p).await;
    let runtime = assessment_runtime(&p).await;
    assert!(runtime.register_assessments().await.is_err());
    enable_assessments(&p).await;
    runtime.register_assessments().await.unwrap();
    runtime.register_assessments().await.unwrap();
    let mut serving = p.login.connect(&p.database).await;
    for statement in [
        "SELECT * FROM underway.task",
        "SELECT * FROM queue_runtime.binding",
        "SELECT * FROM queue_runtime.producer_key",
    ] {
        assert_eq!(
            code(
                &sqlx::query(statement)
                    .execute(&mut serving)
                    .await
                    .unwrap_err()
            )
            .as_deref(),
            Some("42501")
        );
    }
    let producer = ProtectedAssessmentQueue::new(p.installation, p.generation, p.key);
    let invitation = OrdinaryQueue::AssessmentInvitation;
    let finalize = OrdinaryQueue::AssessmentFinalize;
    assert!(
        runtime
            .claim(invitation, Some(Uuid::new_v4()))
            .await
            .is_err()
    );
    assert!(runtime.claim(invitation, None).await.is_err());
    assert!(
        runtime
            .claim(OrdinaryQueue::AssessmentSweep, Some(p.org))
            .await
            .is_err()
    );
    let mut tx = serving.begin().await.unwrap();
    let forged =
        sqlx::query("SELECT queue_runtime.enqueue_assessment_invitation($1,$2,$3,$4,$5,$6)")
            .bind(p.org)
            .bind(job.submission_id)
            .bind(job.signing_generation)
            .bind(job.link_version)
            .bind(p.generation)
            .bind([0u8; 32].as_slice())
            .execute(&mut *tx)
            .await
            .unwrap_err();
    assert_eq!(code(&forged).as_deref(), Some("42501"));
    tx.rollback().await.unwrap();
    assert!(runtime.schedule_assessment(invitation).await.is_err());
    assert!(
        runtime
            .schedule_assessment(OrdinaryQueue::StageEntry)
            .await
            .is_err()
    );
    runtime.register(OrdinaryQueue::StageEntry).await.unwrap();
    let other = insert_task(&p.owner, p.org, p.transition).await;
    let mut tx = serving.begin().await.unwrap();
    producer.invite(&mut tx, job).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(
        runtime
            .claim(invitation, Some(p.org))
            .await
            .unwrap()
            .is_none()
    );
    for stale in [
        ats_core::queue::AssessmentInvitation {
            link_version: 2,
            ..job
        },
        ats_core::queue::AssessmentInvitation {
            signing_generation: 2,
            ..job
        },
        ats_core::queue::AssessmentInvitation {
            organization_id: Uuid::new_v4(),
            ..job
        },
    ] {
        let mut tx = serving.begin().await.unwrap();
        assert!(producer.invite(&mut tx, stale).await.is_err());
        tx.rollback().await.unwrap();
    }
    let mut tx = serving.begin().await.unwrap();
    producer.invite(&mut tx, job).await.unwrap();
    tx.commit().await.unwrap();
    let lease = runtime
        .claim(invitation, Some(p.org))
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE underway.task SET lease_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(lease.task_id()).execute(&p.owner).await.unwrap();
    let replacement = runtime
        .reclaim(invitation, Some(p.org))
        .await
        .unwrap()
        .unwrap();
    assert!(!runtime.complete(&lease).await.unwrap());
    assert!(!runtime.defer(&lease).await.unwrap());
    assert!(runtime.complete(&replacement).await.unwrap());
    let mut tx = serving.begin().await.unwrap();
    producer.invite(&mut tx, job).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        run_assessment(
            &runtime,
            invitation,
            Some(p.org),
            &ExpectAssessment(AssessmentWork::Invitation(job), false)
        )
        .await
        .unwrap(),
        RunOutcome::Deferred
    );
    assert!(producer.recovery_eligible(&mut serving, job).await.unwrap());
    let attempts: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task_attempt WHERE task_queue_name='assessments.invitation_email'")
        .fetch_one(&p.owner).await.unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(
        runtime
            .claim(OrdinaryQueue::StageEntry, Some(p.org))
            .await
            .unwrap()
            .unwrap()
            .task_id(),
        other
    );
    let mut tx = p.owner.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id',$1,true)")
        .bind(p.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let micros: i64 = sqlx::query_scalar("UPDATE assessment_submissions SET status='started',started_at=now(),
        deadline_at=expires_at,notice_version=1,notice_sha256=repeat('0',64) WHERE organization_id=$1 AND id=$2
        RETURNING (extract(epoch FROM deadline_at + interval '30 seconds')*1000000)::bigint")
        .bind(p.org).bind(job.submission_id).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let cutoff = jiff::Timestamp::from_microsecond(micros).unwrap();
    let input = AssessmentFinalization {
        organization_id: p.org,
        submission_id: job.submission_id,
    };
    let mut tx = serving.begin().await.unwrap();
    assert!(
        producer
            .finalize(&mut tx, input, jiff::Timestamp::UNIX_EPOCH)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let mut tx = serving.begin().await.unwrap();
    producer.finalize(&mut tx, input, cutoff).await.unwrap();
    producer
        .defer_finalization(&mut tx, input, cutoff)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        runtime
            .claim(finalize, Some(p.org))
            .await
            .unwrap()
            .is_none()
    );
    let times: Vec<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM created_at+delay)*1000000)::bigint
        FROM underway.task WHERE task_queue_name='assessments.finalize' ORDER BY delay",
    )
    .fetch_all(&p.owner)
    .await
    .unwrap();
    assert_eq!(times, [micros, micros + 1_000_000]);
    sqlx::query(
        "UPDATE underway.task SET delay=interval '0' WHERE task_queue_name='assessments.finalize'",
    )
    .execute(&p.owner)
    .await
    .unwrap();
    assert_eq!(
        run_assessment(
            &runtime,
            finalize,
            Some(p.org),
            &ExpectAssessment(AssessmentWork::Finalize(input), true)
        )
        .await
        .unwrap(),
        RunOutcome::Completed
    );
    for (queue, work) in [
        (OrdinaryQueue::AssessmentSweep, AssessmentWork::Sweep),
        (OrdinaryQueue::AssessmentOverdue, AssessmentWork::Overdue),
    ] {
        assert!(runtime.schedule_assessment(queue).await.unwrap());
        assert!(!runtime.schedule_assessment(queue).await.unwrap());
        assert_eq!(
            run_assessment(&runtime, queue, None, &ExpectAssessment(work, true))
                .await
                .unwrap(),
            RunOutcome::Completed
        );
    }
    serving.close().await.unwrap();
}

#[tokio::test]
async fn assessment_upgrade_keeps_existing_approvals_and_work() {
    let p = provision_with(BEFORE_ASSESSMENTS_SQL).await;
    let runtime = assessment_runtime(&p).await;
    runtime.register(OrdinaryQueue::StageEntry).await.unwrap();
    let id = insert_task(&p.owner, p.org, p.transition).await;
    let before = digest_of(&p.owner, &p.login.name).await;
    let mut tx = p.owner.begin().await.unwrap();
    sqlx::raw_sql(assessment_upgrade())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(before, digest_of(&p.owner, &p.login.name).await);
    // An upgraded installation runs the same routines as a new one.
    let fresh = TestDatabase::create().await;
    let fresh_owner = db::connect(&fresh.settings()).await.unwrap();
    db::migrate(&fresh_owner).await.unwrap();
    sqlx::raw_sql(PROTECTED_QUEUE_SQL)
        .execute(&fresh_owner)
        .await
        .unwrap();
    assert_eq!(routines(&p.owner).await, routines(&fresh_owner).await);
    fresh_owner.close().await;
    assert!(ready(&p).await.unwrap());
    assert!(runtime.register_assessments().await.is_err());
    assert_eq!(
        runtime
            .claim(OrdinaryQueue::StageEntry, Some(p.org))
            .await
            .unwrap()
            .unwrap()
            .task_id(),
        id
    );
}

/// The protected schema as it was installed before the assessment queues existed.
const BEFORE_ASSESSMENTS_SQL: &str =
    include_str!("fixtures/protected_queue_before_assessments.sql");

fn assessment_upgrade() -> &'static str {
    PROTECTED_QUEUE_SQL
        .split_once("-- Assessment queue upgrade")
        .unwrap()
        .1
}

async fn routines(owner: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT pg_get_functiondef(oid) FROM pg_proc
        WHERE pronamespace = 'queue_runtime'::regnamespace ORDER BY oid::regprocedure::text",
    )
    .fetch_all(owner)
    .await
    .unwrap()
}

#[tokio::test]
async fn assessment_upgrade_during_cutover_quarantines_legacy_assessment_tasks() {
    use ats_core::queue::cutover::reconcile_legacy;
    let p = provision_with(BEFORE_ASSESSMENTS_SQL).await;
    sqlx::query("UPDATE queue_runtime.installation SET complete = false")
        .execute(&p.owner)
        .await
        .unwrap();
    let submission = Uuid::new_v4();
    for (queue, step) in [
        (
            "assessments.invitation_email",
            json!({"organization_id": p.org, "submission_id": submission,
                "signing_generation": 1, "link_version": 2}),
        ),
        (
            "assessments.finalize",
            json!({"organization_id": p.org, "submission_id": submission}),
        ),
        ("assessments.sweep", json!({})),
        ("assessments.overdue", json!({})),
    ] {
        sqlx::query("INSERT INTO underway.task_queue(name) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(queue)
            .execute(&p.owner)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO underway.task (id, task_queue_name, input)
            VALUES ($1, $2, jsonb_build_object('job_id', $1::uuid, 'step_index', 0, 'step_input', $3::jsonb))",
        )
        .bind(Uuid::new_v4())
        .bind(queue)
        .bind(step)
        .execute(&p.owner)
        .await
        .unwrap();
    }
    let mut tx = p.owner.begin().await.unwrap();
    sqlx::raw_sql(assessment_upgrade())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = reconcile_legacy(&p.owner, p.installation).await.unwrap();
    assert_eq!((report.promoted, report.quarantined), (0, 4));
}

#[tokio::test]
async fn assessment_cutover_quarantines_even_well_formed_duplicates() {
    use ats_core::queue::cutover::{complete_cutover, reconcile_legacy, retire_quarantined};
    let p = provision().await;
    sqlx::query("UPDATE queue_runtime.installation SET complete=false")
        .execute(&p.owner)
        .await
        .unwrap();
    let mut ids = Vec::new();
    let submission = Uuid::new_v4();
    let issuance = json!({"organization_id": p.org, "submission_id": submission, "signing_generation":1, "link_version":2});
    let mut extra = issuance.clone();
    extra["address"] = json!("unexpected");
    for (queue, step) in [
        ("assessments.invitation_email", issuance.clone()),
        ("assessments.invitation_email", issuance),
        (
            "assessments.finalize",
            json!({"organization_id":p.org, "submission_id": submission}),
        ),
        ("assessments.sweep", json!({})),
        ("assessments.overdue", json!({})),
        ("assessments.invitation_email", extra),
        (
            "assessments.invitation_email",
            json!({"organization_id":p.org, "submission_id":submission,"signing_generation":1,"link_version":2147483648_i64}),
        ),
    ] {
        sqlx::query("INSERT INTO underway.task_queue(name) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(queue)
            .execute(&p.owner)
            .await
            .unwrap();
        let id = Uuid::new_v4();
        ids.push(id);
        sqlx::query("INSERT INTO underway.task (id,task_queue_name,input)
            VALUES ($1, $2,jsonb_build_object('job_id',$1::uuid,'step_index',0,'step_input',$3::jsonb))")
            .bind(id).bind(queue).bind(step).execute(&p.owner).await.unwrap();
    }
    let report = reconcile_legacy(&p.owner, p.installation).await.unwrap();
    assert_eq!((report.promoted, report.quarantined), (0, 7));
    assert!(complete_cutover(&p.owner, p.installation, 1).await.is_err());
    let denied = ready(&p).await.unwrap_err();
    assert_eq!(
        denied.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    for id in ids {
        retire_quarantined(&p.owner, p.installation, id)
            .await
            .unwrap();
    }
    complete_cutover(&p.owner, p.installation, 1).await.unwrap();
    enable_assessments(&p).await;
    let runtime = assessment_runtime(&p).await;
    runtime.register_assessments().await.unwrap();
    for (queue, scope) in [
        (OrdinaryQueue::AssessmentInvitation, Some(p.org)),
        (OrdinaryQueue::AssessmentFinalize, Some(p.org)),
        (OrdinaryQueue::AssessmentSweep, None),
        (OrdinaryQueue::AssessmentOverdue, None),
    ] {
        assert!(runtime.claim(queue, scope).await.unwrap().is_none());
    }
}
