//! Deterministic protected-queue lifecycle fixture with restricted serving and authority
//! logins in distinct databases. A local approval mirror is only a negative fixture.

use std::str::FromStr;

use ats_core::{
    db,
    queue::{
        OrdinaryQueue, PROTECTED_QUEUE_SQL, ProtectedQueueRuntime, ProtectedStageEntryQueue,
        QUEUE_AUTHORITY_SQL, QueueBackend, QueueHandler, RunOutcome, StageEntryInput,
        StageEntryRecovery, run_one,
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
                >= 9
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
    sqlx::query("UPDATE underway.task SET heartbeat = interval '300 milliseconds', timeout = interval '30 seconds' WHERE id=$1")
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
    sqlx::query("UPDATE underway.task SET heartbeat = interval '300 milliseconds', timeout = interval '30 seconds' WHERE id=$1")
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
