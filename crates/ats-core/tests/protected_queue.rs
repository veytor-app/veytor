//! Deterministic protected-queue lifecycle fixture with a restricted login. The approval mirror
//! here is a fixture only. Separate authority integration tests must exercise the real FDW.

use std::str::FromStr;

use ats_core::{
    db,
    queue::{
        OrdinaryQueue, PROTECTED_QUEUE_SQL, ProtectedQueueRuntime, ProtectedStageEntryQueue,
        StageEntryInput, StageEntryRecovery,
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

async fn install(owner: &PgPool, login: &Login, installation: Uuid, org: Uuid) {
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
            queue_runtime.reclaim(text, uuid), queue_runtime.complete(text, uuid, uuid, integer, uuid),
            queue_runtime.stage_entry_recovery_eligible(uuid, uuid) TO \"{0}\";",
        login.name,
    )).execute(&mut *tx).await.unwrap();
    // An independently specified expected signature/binding list for the deterministic fixture.
    let baseline = json!({
        "routines": ["queue_runtime.claim(text, uuid)", "queue_runtime.complete(text, uuid, uuid, integer, uuid)",
            "queue_runtime.ready(uuid)", "queue_runtime.reclaim(text, uuid)", "queue_runtime.stage_entry_recovery_eligible(uuid, uuid)"],
        "bindings": [
            {"queue":"pipeline.stage_entry", "operation":"claim", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"complete", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"reclaim", "scope":"organization", "organization_id":org},
            {"queue":"pipeline.stage_entry", "operation":"recovery", "scope":"organization", "organization_id":org}
        ]
    });
    sqlx::query(
        "INSERT INTO queue_runtime.local_approval (login_name, revision, digest, admission_open)
        VALUES ($1::name, 1, sha256(convert_to($2::jsonb::text, 'UTF8')), true)",
    )
    .bind(&login.name)
    .bind(baseline)
    .execute(&mut *tx)
    .await
    .unwrap();
    for operation in ["claim", "complete", "reclaim", "recovery"] {
        sqlx::query("INSERT INTO queue_runtime.binding (login_name, queue_name, operation, scope, organization_id)
            VALUES ($1::name, 'pipeline.stage_entry', $2, 'organization', $3)")
            .bind(&login.name).bind(operation).bind(org).execute(&mut *tx).await.unwrap();
    }
    // A deterministic fixture for admission and lifecycle tests, not the deployment authority.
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
    let database = TestDatabase::create().await;
    let owner = db::connect(&database.settings()).await.unwrap();
    db::migrate(&owner).await.unwrap();
    let installation = Uuid::new_v4();
    let org = Uuid::new_v4();
    let other_org = Uuid::new_v4();
    let transition = Uuid::new_v4();
    install(&owner, &login, installation, org).await;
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
    // Live operations compare the current authority even on an already connected runtime.
    sqlx::query("UPDATE queue_runtime.current_approval SET admission_open=false")
        .execute(&owner)
        .await
        .unwrap();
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
