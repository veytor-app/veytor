//! The dedicated HNSW indexes of the talent pool (ADR 0012 section 2): which scopes get one, and
//! their lifecycle in `talent_hnsw_indexes`.
//!
//! The serving side only writes registry rows ([`maintain`]). The DDL belongs to the
//! [`IndexExecutor`], which connects as the owner of `talent_profile_embeddings`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection as _, PgConnection, Row};
use uuid::Uuid;

use super::EmbeddingConfiguration;
use crate::ai::Clock;
use crate::db::DbError;
use crate::ids::TalentHnswIndexId;
use crate::repo::tenant_sql;
use crate::secret::Secret;
use crate::tenancy::TenantTx;

/// Above this many eligible embeddings a scope gets a dedicated index.
pub const EXACT_SCAN_LIMIT: u32 = 20_000;
/// `TALENT_DEDICATED_INDEX_MAX_PER_ORG` unless configured.
pub const DEFAULT_MAX_PER_ORG: u32 = 5;
/// A row that has been `building` or `dropping` for longer than this is reported as stuck.
const STUCK_AFTER: Duration = Duration::from_secs(3600);
/// How long a build or a drop waits for a lock. A concurrent build waits for every older
/// snapshot, such as a long dump's, and meanwhile blocks no read and no write of rows, so it
/// waits rather than losing a finished index; the bound keeps a forgotten open transaction from
/// holding [`TABLE_LOCK`] for good.
const LOCK_TIMEOUT: &str = "1h";
/// The session settings of one executor connection: the lock wait, no limit on the statement
/// itself, and every organization's registry rows.
const SESSION: [(&str, &str); 3] = [
    ("lock_timeout", LOCK_TIMEOUT),
    ("statement_timeout", "0"),
    ("talvoro.system_access", "on"),
];
/// The advisory lock of the one build or drop that may run on the embeddings table: PostgreSQL
/// runs one concurrent index statement per table, and one that waits can deadlock the one that runs.
const TABLE_LOCK: &str = "talent_hnsw_table";
/// How long a row is left alone after its first failure in a row. The wait doubles with each
/// further one, up to [`MAX_BACKOFF`].
const FIRST_BACKOFF: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(3600);
/// How long a stopped loop may take to end its working session.
const HANG_UP: Duration = Duration::from_secs(10);
/// The startup message of an executor whose role does not own the embeddings table.
pub const NOT_THE_OWNER: &str =
    "the index executor's role does not own talent_profile_embeddings; see the deployment guide";
/// The startup message of an executor whose role the deployment guide's event trigger does not
/// confine: it is missing, disabled, on another event or limited by a tag filter.
pub const NOT_GUARDED: &str = "the event trigger talvoro_index_guard does not confine the index \
     executor's role; see the deployment guide";

/// Who gets a dedicated index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexPolicy {
    /// A scope above this many eligible embeddings is registered, and one below half of it is
    /// dropped.
    pub exact_scan_limit: u32,
    /// The registry rows one organization can hold, `dropping` ones included.
    pub max_per_org: u32,
}

impl Default for IndexPolicy {
    fn default() -> Self {
        Self {
            exact_scan_limit: EXACT_SCAN_LIMIT,
            max_per_org: DEFAULT_MAX_PER_ORG,
        }
    }
}

/// The operator class expression of an indexable dimension. `None`: the dimension has no index
/// and is always ordered exactly.
fn index_expression(dimensions: i32) -> Option<String> {
    match dimensions {
        768 | 1024 | 1536 => Some(format!(
            "(embedding::vector({dimensions})) vector_cosine_ops"
        )),
        3072 => Some(format!(
            "(embedding::halfvec({dimensions})) halfvec_cosine_ops"
        )),
        _ => None,
    }
}

/// The name of the index of one registry row.
pub fn index_name(id: TalentHnswIndexId) -> String {
    format!("talent_hnsw_{}", id.as_uuid().simple())
}

fn micros(at: Timestamp) -> f64 {
    at.as_microsecond() as f64
}

/// One (unit, configuration digest, dimensions) of an organization.
struct Scope {
    unit: Uuid,
    config_digest: String,
    dimensions: i32,
}

/// The eligible embeddings of `scope`, counted up to one above the policy's limit.
async fn eligible(
    tx: &mut TenantTx,
    scope: &Scope,
    policy: IndexPolicy,
    now: Timestamp,
) -> Result<i64, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT count(*) FROM (
             SELECT 1 FROM talent_profile_embeddings e
             JOIN talent_profiles p ON p.id = e.talent_profile_id AND p.organization_id = $1
             WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2
               AND e.config_digest = $3 AND e.dimensions = $4
               AND talvoro_consent_active($1, p.business_unit_id, p.candidate_id,
                       'talent_pool', p.talent_pool_grant_id, to_timestamp($5::float8 / 1000000))
               AND talvoro_consent_active($1, p.business_unit_id, p.candidate_id,
                       'ai_scoring', p.ai_scoring_grant_id, to_timestamp($5::float8 / 1000000))
             LIMIT $6) AS counted",
    ))
    .bind(organization)
    .bind(scope.unit)
    .bind(&scope.config_digest)
    .bind(scope.dimensions)
    .bind(micros(now))
    .bind(i64::from(policy.exact_scan_limit) + 1)
    .fetch_one(tx.conn())
    .await?)
}

/// Keeps one organization's registry in step with its embeddings: moves to `dropping` each row
/// whose scope fell under half the limit, whose unit is gone, or whose configuration is no longer
/// the organization's, and claims a row for each scope above the limit while the cap allows.
///
/// `configuration` is `None` when the process cannot know it (no LLM gateway): then no row is
/// dropped as stale and none is claimed. `Some(None)` means the organization embeds nothing.
pub async fn maintain(
    tx: &mut TenantTx,
    configuration: Option<Option<&EmbeddingConfiguration>>,
    policy: IndexPolicy,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let is_current = |digest: &str, dimensions: i32| {
        configuration.map(|current| {
            usize::try_from(dimensions)
                .is_ok_and(|d| current.is_some_and(|current| current.digest(d) == digest))
        })
    };

    let registered = sqlx::query(&tenant_sql(
        "SELECT i.id, i.business_unit_id, i.config_digest, i.dimensions,
                EXISTS (SELECT 1 FROM business_units u
                        WHERE u.organization_id = $1 AND u.id = i.business_unit_id) AS unit_exists
         FROM talent_hnsw_indexes i
         WHERE /*tenant*/i.organization_id = $1 AND i.state <> 'dropping'",
    ))
    .bind(organization)
    .fetch_all(tx.conn())
    .await?;
    let mut retired = Vec::new();
    for row in registered {
        let scope = Scope {
            unit: row.try_get("business_unit_id")?,
            config_digest: row.try_get("config_digest")?,
            dimensions: row.try_get("dimensions")?,
        };
        let keep = row.try_get::<bool, _>("unit_exists")?
            && is_current(&scope.config_digest, scope.dimensions) != Some(false)
            && eligible(tx, &scope, policy, now).await? * 2 >= i64::from(policy.exact_scan_limit);
        if !keep {
            retired.push(row.try_get::<Uuid, _>("id")?);
        }
    }

    // A scope with no more stored rows than the limit cannot have more eligible ones.
    let large = sqlx::query(&tenant_sql(
        "SELECT business_unit_id, config_digest, dimensions FROM talent_profile_embeddings
         WHERE /*tenant*/organization_id = $1
         GROUP BY business_unit_id, config_digest, dimensions
         HAVING count(*) > $2
         ORDER BY count(*) DESC, business_unit_id, config_digest, dimensions",
    ))
    .bind(organization)
    .bind(i64::from(policy.exact_scan_limit))
    .fetch_all(tx.conn())
    .await?;
    let mut wanted = Vec::new();
    for row in large {
        let scope = Scope {
            unit: row.try_get("business_unit_id")?,
            config_digest: row.try_get("config_digest")?,
            dimensions: row.try_get("dimensions")?,
        };
        if index_expression(scope.dimensions).is_some()
            && is_current(&scope.config_digest, scope.dimensions) == Some(true)
            && eligible(tx, &scope, policy, now).await? > i64::from(policy.exact_scan_limit)
        {
            wanted.push(scope);
        }
    }

    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('talent_hnsw_claim:' || $1::text, 0))",
    )
    .bind(organization)
    .execute(tx.conn())
    .await?;
    sqlx::query(&tenant_sql(
        "UPDATE talent_hnsw_indexes
         SET state = 'dropping', state_changed_at = to_timestamp($3::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND id = ANY($2) AND state <> 'dropping'",
    ))
    .bind(organization)
    .bind(&retired)
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    for scope in wanted {
        // Every row counts, `dropping` ones included: its index is still on disk.
        sqlx::query(&tenant_sql(
            "INSERT INTO talent_hnsw_indexes (id, organization_id, business_unit_id,
                 config_digest, dimensions, state, created_at, state_changed_at)
             SELECT $2, $1, $3, $4, $5, 'building',
                    to_timestamp($6::float8 / 1000000), to_timestamp($6::float8 / 1000000)
             WHERE (SELECT count(*) FROM talent_hnsw_indexes
                    WHERE /*tenant*/organization_id = $1) < $7
             ON CONFLICT (organization_id, business_unit_id, config_digest, dimensions)
                 DO NOTHING",
        ))
        .bind(organization)
        .bind(Uuid::new_v4())
        .bind(scope.unit)
        .bind(&scope.config_digest)
        .bind(scope.dimensions)
        .bind(micros(now))
        .bind(i64::from(policy.max_per_org))
        .execute(tx.conn())
        .await?;
    }

    let stuck: i64 = sqlx::query_scalar(&tenant_sql(
        "SELECT count(*) FROM talent_hnsw_indexes
         WHERE /*tenant*/organization_id = $1 AND state <> 'ready'
           AND state_changed_at < to_timestamp($2::float8 / 1000000)",
    ))
    .bind(organization)
    .bind(micros(now) - STUCK_AFTER.as_micros() as f64)
    .fetch_one(tx.conn())
    .await?;
    if stuck > 0 {
        tracing::warn!(
            talent_hnsw_registry_stuck = stuck,
            "talent pool indexes are waiting for the index executor"
        );
    }
    Ok(())
}

/// Why an executor pass failed. Fixed text: it is logged.
#[derive(Debug, thiserror::Error)]
pub enum ExecutorError {
    #[error("{NOT_THE_OWNER}")]
    NotTheOwner,
    #[error("{NOT_GUARDED}")]
    NotGuarded,
    #[error("the index executor's database work failed")]
    Database(#[source] sqlx::Error),
    #[error("building or dropping {0} talent pool indexes failed; each is tried again later")]
    Rows(usize),
}

impl From<sqlx::Error> for ExecutorError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// A registry row as the executor reads it.
struct Registered {
    id: Uuid,
    organization: Uuid,
    unit: Uuid,
    config_digest: String,
    dimensions: i32,
    state: String,
}

const ROW: &str = "SELECT id, organization_id, business_unit_id, config_digest, dimensions, state
                   FROM talent_hnsw_indexes";

impl Registered {
    fn read(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            organization: row.try_get("organization_id")?,
            unit: row.try_get("business_unit_id")?,
            config_digest: row.try_get("config_digest")?,
            dimensions: row.try_get("dimensions")?,
            state: row.try_get("state")?,
        })
    }

    /// Every literal comes from the row's typed columns; the digest is checked again because it
    /// is the one text value.
    fn create_statement(&self) -> Option<String> {
        let expression = index_expression(self.dimensions)?;
        let digest = &self.config_digest;
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(format!(
            "CREATE INDEX CONCURRENTLY {} ON talent_profile_embeddings
             USING hnsw ({expression}) WITH (m = 16, ef_construction = 64)
             WHERE organization_id = '{}' AND business_unit_id = '{}'
               AND config_digest = '{digest}' AND dimensions = {}",
            index_name(TalentHnswIndexId::from_uuid(self.id)),
            self.organization,
            self.unit,
            self.dimensions,
        ))
    }
}

/// The failures in a row of one registry row in one state.
struct Backoff {
    failures: u32,
    retry_at: Timestamp,
}

/// The wait after the `failures`th failure in a row.
fn backoff(failures: u32) -> Duration {
    let factor = 2_u32.saturating_pow(failures.saturating_sub(1));
    FIRST_BACKOFF.saturating_mul(factor).min(MAX_BACKOFF)
}

/// What a pass did with one row.
enum Outcome {
    Done,
    /// Another session works on the row or on the table.
    Skipped,
}

/// Builds and drops the registered indexes, as the owner of `talent_profile_embeddings`. Every
/// row gets a connection of its own, closed when its work ends or is cancelled, so its session
/// locks never outlive it. One build or drop runs at a time, across every executor.
#[derive(Clone)]
pub struct IndexExecutor {
    options: Secret<PgConnectOptions>,
    clock: Arc<dyn Clock>,
    /// By row ID and state. Kept in memory and shared by every clone: a restart tries once more.
    backoffs: Arc<Mutex<HashMap<(Uuid, String), Backoff>>>,
}

impl std::fmt::Debug for IndexExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexExecutor").finish_non_exhaustive()
    }
}

impl IndexExecutor {
    pub fn new(options: Secret<PgConnectOptions>, clock: Arc<dyn Clock>) -> Self {
        Self {
            options,
            clock,
            backoffs: Arc::default(),
        }
    }

    fn backoffs(&self) -> std::sync::MutexGuard<'_, HashMap<(Uuid, String), Backoff>> {
        // Every update is one call on the map, so a panic cannot leave it half written.
        self.backoffs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn connect(&self) -> Result<PgConnection, sqlx::Error> {
        let options = self.options.expose().clone().options(SESSION);
        PgConnection::connect_with(&options).await
    }

    /// Fails unless the role this executor connects as owns the embeddings table: a role that was
    /// never adopted can build nothing.
    pub async fn check_ownership(&self) -> Result<(), ExecutorError> {
        let mut connection = self.connect().await?;
        let owns: Option<bool> = sqlx::query_scalar(
            "SELECT pg_get_userbyid(relowner) = current_user FROM pg_class
             WHERE oid = to_regclass('talent_profile_embeddings')",
        )
        .fetch_optional(&mut connection)
        .await?;
        connection.close().await?;
        match owns {
            Some(true) => Ok(()),
            _ => Err(ExecutorError::NotTheOwner),
        }
    }

    /// Fails unless this database holds the event trigger that confines the index role: it fires
    /// on `ddl_command_start`, for every tag, in ordinary sessions. Only the executor that runs as
    /// that role needs it, so a single-role install does not call this.
    pub async fn check_guard(&self) -> Result<(), ExecutorError> {
        let mut connection = self.connect().await?;
        let guarded: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_catalog.pg_event_trigger
                 WHERE evtname = 'talvoro_index_guard' AND evtevent = 'ddl_command_start'
                   AND evttags IS NULL AND evtenabled IN ('O', 'A'))",
        )
        .fetch_one(&mut connection)
        .await?;
        connection.close().await?;
        if guarded {
            Ok(())
        } else {
            Err(ExecutorError::NotGuarded)
        }
    }

    /// One pass over the rows in `building` or `dropping` that no live session works on and
    /// that are not waiting after a failure.
    pub async fn run_once(&self) -> Result<(), ExecutorError> {
        self.pass(&Mutex::new(None)).await
    }

    /// [`Self::run_once`], which keeps in `working` the server process of the connection that
    /// works on a row, for a caller that cancels the pass.
    async fn pass(&self, working: &Mutex<Option<i32>>) -> Result<(), ExecutorError> {
        let mut connection = self.connect().await?;
        let pending: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, state FROM talent_hnsw_indexes WHERE state <> 'ready'
             ORDER BY state_changed_at, id",
        )
        .fetch_all(&mut connection)
        .await?;
        connection.close().await?;
        // A row that is gone, ready or in another state starts again.
        self.backoffs()
            .retain(|row, _| pending.iter().any(|pending| pending == row));
        let mut failed = 0;
        for row in pending {
            let now = self.clock.now();
            if self.backoffs().get(&row).is_some_and(|b| now < b.retry_at) {
                continue;
            }
            let id = row.0;
            let mut connection = self.connect().await?;
            let process: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut connection)
                .await?;
            *working.lock().unwrap_or_else(PoisonError::into_inner) = Some(process);
            let worked = self.work(&mut connection, id).await;
            // Unlocked here, because the server sees a closed connection only later and the next
            // row would be skipped. A connection that cannot unlock releases by closing.
            let _ = sqlx::query("SELECT pg_advisory_unlock_all()")
                .execute(&mut connection)
                .await;
            let closed = connection.close().await;
            *working.lock().unwrap_or_else(PoisonError::into_inner) = None;
            match worked.and_then(|outcome| closed.map(|()| outcome)) {
                Ok(Outcome::Done) => {
                    self.backoffs().remove(&row);
                }
                Ok(Outcome::Skipped) => {}
                Err(error) => {
                    tracing::warn!(
                        index = %index_name(TalentHnswIndexId::from_uuid(id)),
                        sqlstate = error.as_database_error().and_then(|e| e.code()).as_deref(),
                        "a talent pool index could not be changed"
                    );
                    failed += 1;
                    self.record_failure(row);
                }
            }
        }
        match failed {
            0 => Ok(()),
            failed => Err(ExecutorError::Rows(failed)),
        }
    }

    fn record_failure(&self, row: (Uuid, String)) {
        let now = self.clock.now();
        let mut backoffs = self.backoffs();
        let entry = backoffs.entry(row).or_insert(Backoff {
            failures: 0,
            retry_at: now,
        });
        entry.failures = entry.failures.saturating_add(1);
        entry.retry_at = SignedDuration::try_from(backoff(entry.failures))
            .ok()
            .and_then(|wait| now.checked_add(wait).ok())
            .unwrap_or(Timestamp::MAX);
    }

    async fn work(&self, connection: &mut PgConnection, id: Uuid) -> Result<Outcome, sqlx::Error> {
        // Neither lock waits: a row that cannot be worked on now is left for a later pass.
        for key in [TABLE_LOCK.to_owned(), format!("talent_hnsw:{id}")] {
            let held: bool =
                sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
                    .bind(key)
                    .fetch_one(&mut *connection)
                    .await?;
            if !held {
                return Ok(Outcome::Skipped);
            }
        }
        // Read under the lock: the row may have changed since it was listed.
        let Some(row) = sqlx::query(&format!("{ROW} WHERE id = $1"))
            .bind(id)
            .fetch_optional(&mut *connection)
            .await?
        else {
            return Ok(Outcome::Done);
        };
        let row = Registered::read(&row)?;
        let name = index_name(TalentHnswIndexId::from_uuid(id));
        let drop = format!("DROP INDEX CONCURRENTLY IF EXISTS {name}");
        match row.state.as_str() {
            "building" => {
                let Some(create) = row.create_statement() else {
                    return Ok(Outcome::Done);
                };
                // A cancelled or failed build leaves an invalid index; a build whose readiness
                // update was lost leaves a valid one.
                let valid: Option<bool> = sqlx::query_scalar(
                    "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass($1)",
                )
                .bind(&name)
                .fetch_optional(&mut *connection)
                .await?;
                if valid == Some(false) {
                    sqlx::query(&drop)
                        .persistent(false)
                        .execute(&mut *connection)
                        .await?;
                }
                if valid != Some(true) {
                    sqlx::query(&create)
                        .persistent(false)
                        .execute(&mut *connection)
                        .await?;
                }
                let ready = sqlx::query(
                    "UPDATE talent_hnsw_indexes
                     SET state = 'ready', state_changed_at = to_timestamp($2::float8 / 1000000)
                     WHERE id = $1 AND state = 'building'",
                )
                .bind(id)
                .bind(micros(self.clock.now()))
                .execute(&mut *connection)
                .await?
                .rows_affected();
                if ready == 0 {
                    sqlx::query(&drop)
                        .persistent(false)
                        .execute(&mut *connection)
                        .await?;
                }
            }
            "dropping" => {
                sqlx::query(&drop)
                    .persistent(false)
                    .execute(&mut *connection)
                    .await?;
                // The row holds its slot until the index is really gone.
                sqlx::query(
                    "DELETE FROM talent_hnsw_indexes
                     WHERE id = $1 AND state = 'dropping' AND to_regclass($2) IS NULL",
                )
                .bind(id)
                .bind(&name)
                .execute(&mut *connection)
                .await?;
            }
            _ => {}
        }
        Ok(Outcome::Done)
    }

    /// Ends the server process of a cancelled pass. A dropped connection alone leaves a build or
    /// its lock wait running, with the table's lock, until the statement ends.
    async fn hang_up(&self, process: i32) -> Result<(), sqlx::Error> {
        let mut connection = self.connect().await?;
        sqlx::query("SELECT pg_terminate_backend($1, $2)")
            .bind(process)
            .bind(i64::try_from(HANG_UP.as_millis()).unwrap_or(i64::MAX))
            .execute(&mut connection)
            .await?;
        connection.close().await
    }

    /// Checks ownership, then passes every `poll`, until `shutdown` resolves. A database error
    /// leaves the check for the next poll. A role that does not own the table makes no pass. A
    /// pass in flight at shutdown is cancelled, and the next executor takes its rows over.
    pub async fn run(&self, poll: Duration, shutdown: impl Future<Output = ()>) {
        let working = Mutex::new(None);
        let passes = async {
            let mut ticks = tokio::time::interval(poll);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut owner = false;
            let mut reported = false;
            loop {
                ticks.tick().await;
                if !owner {
                    match self.check_ownership().await {
                        Ok(()) => owner = true,
                        Err(error @ ExecutorError::NotTheOwner) => {
                            tracing::error!(%error, "the talent pool index executor did not start");
                            std::future::pending::<()>().await;
                        }
                        Err(error) => {
                            if !reported {
                                tracing::warn!(
                                    %error,
                                    "the index executor could not check its role; it tries again"
                                );
                                reported = true;
                            }
                            continue;
                        }
                    }
                }
                if let Err(error) = self.pass(&working).await {
                    tracing::warn!(%error, "an index executor pass failed");
                }
            }
        };
        tokio::select! {
            () = passes => {},
            () = shutdown => {},
        }
        let process = *working.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(process) = process {
            let hung_up = tokio::time::timeout(HANG_UP, self.hang_up(process)).await;
            if !matches!(hung_up, Ok(Ok(()))) {
                tracing::warn!("the index executor could not end its cancelled session");
            }
        }
    }
}
