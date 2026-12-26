//! Tenant and system transactions (ADR 0003 §1).
//!
//! Row-level security on every tenant table reads two transaction-local settings:
//! `talvoro.organization_id`, set by a [`TenantTx`], and `talvoro.system_access`, set by a
//! [`SystemTx`]. Both are set with `set_config(…, true)`, so they end with the transaction and a
//! pooled connection never carries a tenant into the next request. Without either setting the
//! policies match no row.
//!
//! - A [`TenantTx`] is opened from a [`TenantScope`], and only `ats-core`'s authentication
//!   functions hand out a scope (after a session lookup or a sign-in). The API's `AuthContext` is
//!   therefore the only public way to obtain one. Repository functions in [`crate::repo`] take
//!   `&mut TenantTx`, still filter explicitly by its organization (REL-01), and are the only code
//!   that runs SQL in it.
//! - A [`SystemTx`] may read and write across tenants. Its constructor is `pub(crate)`: only named
//!   system-scope functions in `ats-core` (session lookup, sign-in lookup, bootstrap, cleanup) open
//!   one.

use std::time::Duration;

use sqlx::{
    PgConnection, PgPool, Postgres, TransactionManager, pool::PoolConnection,
    postgres::PgTransactionManager,
};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::OrganizationId;

// SQLx 0.8 records transaction depth only after PostgreSQL acknowledges BEGIN.
// Until then its normal rollback-on-drop is a no-op. Keep checkout and every
// subsequent query in the caller, shielding only the BEGIN round trip.
async fn begin_transaction(pool: &PgPool) -> Result<ScopedTransaction, DbError> {
    let conn = pool.acquire().await?;
    let limit = pool.options().get_acquire_timeout();
    tokio::spawn(ScopedTransaction::start(conn, limit))
        .await
        .map_err(|error| DbError::Query(Box::new(error)))?
}

#[derive(Debug)]
struct ScopedTransaction {
    conn: PoolConnection<Postgres>,
    state: TransactionState,
}

#[derive(Debug)]
enum TransactionState {
    Starting,
    Open,
    Finished,
}

impl ScopedTransaction {
    async fn start(conn: PoolConnection<Postgres>, limit: Duration) -> Result<Self, DbError> {
        let mut tx = Self {
            conn,
            state: TransactionState::Starting,
        };
        tokio::time::timeout(limit, PgTransactionManager::begin(&mut tx.conn, None))
            .await
            .map_err(|_| sqlx::Error::Io(std::io::ErrorKind::TimedOut.into()))??;
        tx.state = TransactionState::Open;
        Ok(tx)
    }

    async fn commit(mut self) -> Result<(), sqlx::Error> {
        PgTransactionManager::commit(&mut self.conn).await?;
        self.state = TransactionState::Finished;
        Ok(())
    }

    async fn rollback(mut self) -> Result<(), sqlx::Error> {
        PgTransactionManager::rollback(&mut self.conn).await?;
        self.state = TransactionState::Finished;
        Ok(())
    }
}

impl Drop for ScopedTransaction {
    fn drop(&mut self) {
        match self.state {
            // Never recycle a connection whose BEGIN outcome is unknown.
            TransactionState::Starting => self.conn.close_on_drop(),
            // Includes a completed task whose caller left before collecting it.
            TransactionState::Open => PgTransactionManager::start_rollback(&mut self.conn),
            TransactionState::Finished => {}
        }
    }
}

// Lock-based operations must see transactions committed while the lock was unavailable.
async fn begin_read_committed(pool: &PgPool) -> Result<ScopedTransaction, DbError> {
    let mut tx = begin_transaction(pool).await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx.conn)
        .await?;
    Ok(tx)
}

// Use one snapshot for read operations that assemble a response from several queries.
async fn begin_read_snapshot(pool: &PgPool) -> Result<ScopedTransaction, DbError> {
    let mut tx = begin_transaction(pool).await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx.conn)
        .await?;
    Ok(tx)
}

/// Proof that the holder authenticated as a principal of one organization. Only `ats-core`
/// creates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TenantScope {
    organization_id: OrganizationId,
}

impl TenantScope {
    pub(crate) fn new(organization_id: OrganizationId) -> Self {
        Self { organization_id }
    }

    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }
}

/// A database transaction bound to one organization.
///
/// Each one gets a random identity when it begins, so a value bound to one transaction (a
/// [`crate::privacy::guard::ConsentProof`]) is refused by every other (ADR 0004 §2).
#[derive(Debug)]
pub struct TenantTx {
    tx: ScopedTransaction,
    organization_id: OrganizationId,
    identity: Uuid,
}

impl TenantTx {
    /// Begins a transaction and binds it to the scope's organization for its whole lifetime.
    pub async fn begin(pool: &PgPool, scope: &TenantScope) -> Result<Self, DbError> {
        Self::bind_scope(begin_transaction(pool).await?, scope).await
    }

    /// Begins a tenant transaction whose reads share a single PostgreSQL snapshot.
    pub async fn begin_repeatable_read(
        pool: &PgPool,
        scope: &TenantScope,
    ) -> Result<Self, DbError> {
        let mut tx = begin_transaction(pool).await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx.conn)
            .await?;
        Self::bind_scope(tx, scope).await
    }

    /// [`Self::begin_repeatable_read`] with every lock wait bounded by `lock_timeout`, as
    /// [`Self::begin_guarded`] bounds them: one snapshot for the parts of an answer and the row
    /// that records it.
    pub async fn begin_guarded_snapshot(
        pool: &PgPool,
        scope: &TenantScope,
        lock_timeout: Duration,
    ) -> Result<Self, DbError> {
        let mut tx = Self::begin_repeatable_read(pool, scope).await?;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(lock_timeout_setting(lock_timeout))
            .execute(&mut *tx.tx.conn)
            .await?;
        Ok(tx)
    }

    /// Begins a write transaction whose queries see changes committed while it waited for a lock.
    pub async fn begin_read_committed(pool: &PgPool, scope: &TenantScope) -> Result<Self, DbError> {
        Self::bind_scope(begin_read_committed(pool).await?, scope).await
    }

    /// Begins a read-only transaction with one snapshot for the scope's organization.
    pub async fn begin_read_snapshot(pool: &PgPool, scope: &TenantScope) -> Result<Self, DbError> {
        Self::bind_scope(begin_read_snapshot(pool).await?, scope).await
    }

    async fn bind_scope(mut tx: ScopedTransaction, scope: &TenantScope) -> Result<Self, DbError> {
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(scope.organization_id.to_string())
            .execute(&mut *tx.conn)
            .await?;
        Ok(Self {
            tx,
            organization_id: scope.organization_id,
            identity: Uuid::new_v4(),
        })
    }

    /// Begins the read-only snapshot of one analytics request (ADR 0021 A1), with a ceiling on
    /// every statement and lock wait.
    ///
    /// Its statements aggregate many rows and run a few times each, so it also sets, for this
    /// transaction only: no JIT, whose compile time exceeded half a second a statement at
    /// volume; a `work_mem` that keeps a year's cohort out of temporary files; and a plan for the
    /// parameters of each execution.
    pub(crate) async fn begin_analytics(
        pool: &PgPool,
        scope: &TenantScope,
        statement_timeout: Duration,
        lock_timeout: Duration,
    ) -> Result<Self, DbError> {
        let mut tx = begin_read_snapshot(pool).await?;
        sqlx::query(
            "SELECT set_config('talvoro.organization_id', $1, true), \
                    set_config('statement_timeout', $2, true), \
                    set_config('lock_timeout', $3, true), \
                    set_config('jit', 'off', true), \
                    set_config('work_mem', '64MB', true), \
                    set_config('plan_cache_mode', 'force_custom_plan', true)",
        )
        .bind(scope.organization_id.to_string())
        .bind(statement_timeout.as_millis().to_string())
        .bind(lock_timeout_setting(lock_timeout))
        .execute(&mut *tx.conn)
        .await?;
        Ok(Self {
            tx,
            organization_id: scope.organization_id,
            identity: Uuid::new_v4(),
        })
    }

    /// Begins a guarded transaction (ADR 0007 §1): its first statement sets `READ COMMITTED`, so
    /// a role or database default of `REPEATABLE READ` cannot give it a snapshot taken before
    /// its locks, and `lock_timeout` bounds every lock wait before its first lock. A lock that is
    /// not granted in time fails the statement with [`DbError::LockTimeout`]. Dropping the
    /// transaction only queues its `ROLLBACK`, so its locks are held until the database gets
    /// it; [`TenantTx::rollback`] waits for their release.
    pub async fn begin_guarded(
        pool: &PgPool,
        scope: &TenantScope,
        lock_timeout: Duration,
    ) -> Result<Self, DbError> {
        let mut tx = begin_transaction(pool).await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx.conn)
            .await?;
        sqlx::query(
            "SELECT set_config('talvoro.organization_id', $1, true), \
                    set_config('lock_timeout', $2, true)",
        )
        .bind(scope.organization_id.to_string())
        .bind(lock_timeout_setting(lock_timeout))
        .execute(&mut *tx.conn)
        .await?;
        Ok(Self {
            tx,
            organization_id: scope.organization_id,
            identity: Uuid::new_v4(),
        })
    }

    /// The organization every query in this transaction belongs to.
    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }

    /// Ends every later statement of this transaction that runs longer than `limit`, with
    /// [`DbError::BudgetExceeded`].
    pub async fn limit_statements(&mut self, limit: Duration) -> Result<(), DbError> {
        sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(lock_timeout_setting(limit))
            .execute(&mut *self.tx.conn)
            .await?;
        Ok(())
    }

    pub async fn commit(self) -> Result<(), DbError> {
        Ok(self.tx.commit().await?)
    }

    /// Rolls back and waits for the database's answer, so the transaction's locks are
    /// released on return. A drop only queues the `ROLLBACK`.
    pub async fn rollback(self) -> Result<(), DbError> {
        Ok(self.tx.rollback().await?)
    }

    pub(crate) fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx.conn
    }

    /// The random identity this transaction got when it began.
    pub(crate) fn identity(&self) -> Uuid {
        self.identity
    }
}

/// `lock_timeout` or `statement_timeout` in whole milliseconds, at least one: PostgreSQL reads
/// `0` as "no timeout".
fn lock_timeout_setting(timeout: Duration) -> String {
    format!("{}ms", timeout.as_millis().max(1))
}

/// A read-only transaction bound to one organization, for the public job reads (ADR 0005 §2).
///
/// It is not a [`TenantTx`]: no [`TenantScope`] opens it, and no repository function of a
/// tenant accepts it. Only the public reads (`jobs::public`, `career_site::public`) take it, so a public route reaches no
/// other tenant data, even by mistake. PostgreSQL refuses writes in the read-only snapshot, and
/// row-level security applies as for any tenant transaction.
#[derive(Debug)]
pub struct PublicReadTx {
    tx: ScopedTransaction,
    organization_id: OrganizationId,
}

impl PublicReadTx {
    /// Begins a read-only snapshot bound to `organization_id`.
    pub(crate) async fn begin(
        pool: &PgPool,
        organization_id: OrganizationId,
    ) -> Result<Self, DbError> {
        let mut tx = begin_read_snapshot(pool).await?;
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(organization_id.to_string())
            .execute(&mut *tx.conn)
            .await?;
        Ok(Self {
            tx,
            organization_id,
        })
    }

    /// The organization every query in this transaction belongs to.
    pub(crate) fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }

    pub(crate) async fn commit(self) -> Result<(), DbError> {
        Ok(self.tx.commit().await?)
    }

    pub(crate) fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx.conn
    }
}

/// A transaction that may cross tenants. Only named system-scope functions in `ats-core` open
/// one.
#[derive(Debug)]
pub(crate) struct SystemTx {
    tx: ScopedTransaction,
}

impl SystemTx {
    pub(crate) async fn begin(pool: &PgPool) -> Result<Self, DbError> {
        Self::bind_scope(begin_transaction(pool).await?).await
    }

    pub(crate) async fn begin_read_committed(pool: &PgPool) -> Result<Self, DbError> {
        Self::bind_scope(begin_read_committed(pool).await?).await
    }

    async fn bind_scope(mut tx: ScopedTransaction) -> Result<Self, DbError> {
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx.conn)
            .await?;
        Ok(Self { tx })
    }

    pub(crate) async fn commit(self) -> Result<(), DbError> {
        Ok(self.tx.commit().await?)
    }

    pub(crate) async fn rollback(self) -> Result<(), DbError> {
        Ok(self.tx.rollback().await?)
    }

    pub(crate) fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx.conn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interrupted_begin_discards_uncertain_connections_and_rolls_back_unclaimed_starts() {
        use sqlx::Connection;

        let db = crate::testing::TestDatabase::create().await;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with(db.connect_options())
            .await
            .unwrap();
        let limit = Duration::from_secs(4);
        let pid = "SELECT pg_backend_pid()";
        let mut conn = pool.acquire().await.unwrap();
        let before: i32 = sqlx::query_scalar(pid).fetch_one(&mut *conn).await.unwrap();
        {
            // A local BEGIN can finish on its first poll. Queue it behind a query
            // blocked by another session so SQLx cannot receive its acknowledgment.
            let mut blocker = PgConnection::connect_with(&db.connect_options())
                .await
                .unwrap();
            let mut lock = blocker.begin().await.unwrap();
            let acquire = "SELECT pg_advisory_xact_lock(pg_backend_pid()::bigint)";
            sqlx::query("SELECT pg_advisory_xact_lock($1::bigint)")
                .bind(i64::from(before))
                .execute(&mut *lock)
                .await
                .unwrap();
            tokio::select! {
                result = sqlx::query(acquire).execute(&mut *conn) => panic!("unexpected lock result: {result:?}"),
                ready = tokio::time::timeout(limit, async {
                    while !sqlx::query_scalar::<_, bool>("SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))")
                        .bind(before)
                        .fetch_one(&mut *lock)
                        .await
                        .unwrap()
                    {
                        tokio::task::yield_now().await;
                    }
                }) => ready.expect("query never blocked"),
            }
            let mut start = Box::pin(ScopedTransaction::start(conn, limit));
            std::future::poll_fn(|cx| {
                assert!(start.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            drop(start);
            lock.rollback().await.unwrap();
        }
        let mut replacement = pool.acquire().await.unwrap();
        let after: i32 = sqlx::query_scalar(pid)
            .fetch_one(&mut *replacement)
            .await
            .unwrap();
        assert_ne!(before, after);

        // Drop the completed result without ever taking delivery of it.
        let start = tokio::spawn(ScopedTransaction::start(replacement, limit));
        tokio::time::timeout(limit, async {
            while !start.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(start);
        let mut reused = tokio::time::timeout(limit, pool.acquire())
            .await
            .unwrap()
            .unwrap();
        let recovered: i32 = sqlx::query_scalar(pid)
            .fetch_one(&mut *reused)
            .await
            .unwrap();
        assert_eq!(after, recovered);
        drop(reused);
        begin_read_snapshot(&pool)
            .await
            .unwrap()
            .rollback()
            .await
            .unwrap();
        pool.close().await;
    }

    #[test]
    fn the_lock_timeout_is_never_zero() {
        assert_eq!(lock_timeout_setting(Duration::from_secs(2)), "2000ms");
        assert_eq!(lock_timeout_setting(Duration::from_micros(10)), "1ms");
        assert_eq!(lock_timeout_setting(Duration::ZERO), "1ms");
    }

    #[tokio::test]
    async fn a_statement_limit_below_a_millisecond_still_limits() {
        let db = crate::testing::TestDatabase::create().await;
        let pool = sqlx::PgPool::connect_with(db.connect_options())
            .await
            .unwrap();
        for limit in [Duration::ZERO, Duration::from_nanos(1)] {
            let scope = TenantScope::new(OrganizationId::new());
            let mut tx = TenantTx::begin(&pool, &scope).await.unwrap();
            tx.limit_statements(limit).await.unwrap();
            // Takes far longer than a millisecond on any host.
            let cancelled = sqlx::query("SELECT count(*) FROM generate_series(1, 20000000)")
                .execute(tx.conn())
                .await
                .map_err(DbError::from);
            assert!(
                matches!(cancelled, Err(DbError::BudgetExceeded)),
                "{limit:?}"
            );
        }
    }
}
