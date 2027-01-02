//! Disposable protected installation and independent approval authority for queue and API tests.

use crate::{
    db,
    queue::{PROTECTED_QUEUE_SQL, ProtectedQueueRuntime, QUEUE_AUTHORITY_SQL, StageEntryProducer},
    testing::TestDatabase,
};
use sqlx::{Connection, Executor, PgConnection, PgPool, postgres::PgConnectOptions};
use std::str::FromStr;
use uuid::Uuid;

pub struct Login {
    pub admin: PgConnectOptions,
    pub name: String,
    pub password: String,
}

impl Login {
    pub async fn create() -> Self {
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

    pub async fn connect(&self, db: &TestDatabase) -> PgConnection {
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

pub struct Authority {
    pub database: TestDatabase,
    pub reader: Login,
    pub owner: Login,
}

impl Authority {
    pub async fn create(installation: Uuid) -> Self {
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

    pub async fn connect(&self) -> PgConnection {
        self.owner.connect(&self.database).await
    }

    pub async fn set_approval(
        &self,
        installation: Uuid,
        login: &Login,
        baseline: &serde_json::Value,
    ) {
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

    pub async fn install_reader(&self, tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) {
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

pub struct Provisioned {
    pub owner: PgPool,
    pub database: TestDatabase,
    pub authority: Authority,
    pub login: Login,
    pub installation: Uuid,
    pub org: Uuid,
    pub unit: crate::ids::BusinessUnitId,
    pub transition: Uuid,
    pub producer: StageEntryProducer,
    pub generation: Uuid,
    pub key: [u8; 32],
}

pub async fn digest_of(owner: &PgPool, login: &str) -> Vec<u8> {
    sqlx::query_scalar(
        "SELECT sha256(convert_to(queue_runtime.effective_baseline($1::name)::text,'UTF8'))",
    )
    .bind(login)
    .fetch_one(owner)
    .await
    .unwrap()
}

pub async fn provision() -> Provisioned {
    provision_with(PROTECTED_QUEUE_SQL).await
}

pub async fn provision_with(schema: &str) -> Provisioned {
    use crate::ids::UserId;
    use crate::testing::{self, pipeline::insert_application};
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
        unit,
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
pub async fn publish_and_reopen(p: &Provisioned, revision: i64) {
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

pub async fn assessment_runtime(p: &Provisioned) -> ProtectedQueueRuntime {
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

pub async fn enable_assessments(p: &Provisioned) {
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
