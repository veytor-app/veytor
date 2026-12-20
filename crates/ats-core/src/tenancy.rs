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

use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::OrganizationId;

// Lock-based operations must see transactions committed while the lock was unavailable.
async fn begin_read_committed(pool: &PgPool) -> Result<Transaction<'static, Postgres>, DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

// Use one snapshot for read operations that assemble a response from several queries.
async fn begin_read_snapshot(pool: &PgPool) -> Result<Transaction<'static, Postgres>, DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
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
    tx: Transaction<'static, Postgres>,
    organization_id: OrganizationId,
    identity: Uuid,
}

impl TenantTx {
    /// Begins a transaction and binds it to the scope's organization for its whole lifetime.
    pub async fn begin(pool: &PgPool, scope: &TenantScope) -> Result<Self, DbError> {
        Self::bind_scope(pool.begin().await?, scope).await
    }

    /// Begins a tenant transaction whose reads share a single PostgreSQL snapshot.
    pub async fn begin_repeatable_read(
        pool: &PgPool,
        scope: &TenantScope,
    ) -> Result<Self, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await?;
        Self::bind_scope(tx, scope).await
    }

    /// Begins a write transaction whose queries see changes committed while it waited for a lock.
    pub async fn begin_read_committed(pool: &PgPool, scope: &TenantScope) -> Result<Self, DbError> {
        Self::bind_scope(begin_read_committed(pool).await?, scope).await
    }

    /// Begins a read-only transaction with one snapshot for the scope's organization.
    pub async fn begin_read_snapshot(pool: &PgPool, scope: &TenantScope) -> Result<Self, DbError> {
        Self::bind_scope(begin_read_snapshot(pool).await?, scope).await
    }

    async fn bind_scope(
        mut tx: Transaction<'static, Postgres>,
        scope: &TenantScope,
    ) -> Result<Self, DbError> {
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(scope.organization_id.to_string())
            .execute(&mut *tx)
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
    /// not granted in time fails the statement with [`DbError::LockTimeout`]; dropping the
    /// transaction then rolls it back and releases every lock it holds.
    pub async fn begin_guarded(
        pool: &PgPool,
        scope: &TenantScope,
        lock_timeout: Duration,
    ) -> Result<Self, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "SELECT set_config('talvoro.organization_id', $1, true), \
                    set_config('lock_timeout', $2, true)",
        )
        .bind(scope.organization_id.to_string())
        .bind(lock_timeout_setting(lock_timeout))
        .execute(&mut *tx)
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

    pub async fn commit(self) -> Result<(), DbError> {
        Ok(self.tx.commit().await?)
    }

    pub(crate) async fn rollback(self) -> Result<(), DbError> {
        Ok(self.tx.rollback().await?)
    }

    pub(crate) fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx
    }

    /// The random identity this transaction got when it began.
    pub(crate) fn identity(&self) -> Uuid {
        self.identity
    }
}

/// `lock_timeout` in whole milliseconds, at least one: PostgreSQL reads `0` as "no timeout".
fn lock_timeout_setting(timeout: Duration) -> String {
    format!("{}ms", timeout.as_millis().max(1))
}

/// A read-only transaction bound to one organization, for the public job reads (ADR 0005 §2).
///
/// It is not a [`TenantTx`]: no [`TenantScope`] opens it, and no repository function of a
/// tenant accepts it. Only the functions of `jobs::public` take it, so a public route reaches no
/// other tenant data, even by mistake. PostgreSQL refuses writes in the read-only snapshot, and
/// row-level security applies as for any tenant transaction.
#[derive(Debug)]
pub struct PublicReadTx {
    tx: Transaction<'static, Postgres>,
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
            .execute(&mut *tx)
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
        &mut self.tx
    }
}

/// A transaction that may cross tenants. Only named system-scope functions in `ats-core` open
/// one.
#[derive(Debug)]
pub(crate) struct SystemTx {
    tx: Transaction<'static, Postgres>,
}

impl SystemTx {
    pub(crate) async fn begin_read_snapshot(pool: &PgPool) -> Result<Self, DbError> {
        Self::bind_scope(begin_read_snapshot(pool).await?).await
    }

    pub(crate) async fn begin(pool: &PgPool) -> Result<Self, DbError> {
        Self::bind_scope(pool.begin().await?).await
    }

    pub(crate) async fn begin_read_committed(pool: &PgPool) -> Result<Self, DbError> {
        Self::bind_scope(begin_read_committed(pool).await?).await
    }

    async fn bind_scope(mut tx: Transaction<'static, Postgres>) -> Result<Self, DbError> {
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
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
        &mut self.tx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_timeout_is_never_zero() {
        assert_eq!(lock_timeout_setting(Duration::from_secs(2)), "2000ms");
        assert_eq!(lock_timeout_setting(Duration::from_micros(10)), "1ms");
        assert_eq!(lock_timeout_setting(Duration::ZERO), "1ms");
    }
}
