//! The guarded write of the screening settings (async screening spec §4, ADR 0007 §1).
//!
//! Every write of a channel account or a question set runs in one guarded transaction
//! ([`TenantTx::begin_guarded`]). It takes the organization row (`FOR NO KEY UPDATE`, the lock
//! of the team writes), the caller's `users` row and `sessions` row (`FOR SHARE`), and reads the
//! clock after the last lock. It decides on those rows, never on the permissions the request was
//! authenticated with: a session that a reset, a password change, a deactivation, or a sign-out
//! ended, or a caller demoted while the request was in flight, leaves nothing stored. An API key
//! is re-read the same way: its row is locked and must still be live.

use std::time::Duration;

use jiff::Timestamp;
use sqlx::PgPool;

use crate::ai::Clock;
use crate::auth::UserStatus;
use crate::auth::permissions::Permissions;
use crate::db::DbError;
use crate::ids::{ApiKeyId, SessionId, UserId};
use crate::repo;
use crate::tenancy::{TenantScope, TenantTx};

/// The timing of one guarded write.
#[derive(Clone, Copy)]
pub struct Guard<'a> {
    /// Read once, after the last lock is held: the decision time.
    pub clock: &'a dyn Clock,
    /// Bounds every lock wait (ADR 0007 §1).
    pub lock_timeout: Duration,
}

/// Who writes.
#[derive(Clone, Copy)]
pub enum Caller<'a> {
    Session {
        user_id: UserId,
        session_id: SessionId,
    },
    /// An API key. Its grant never changes after creation, so the permissions it was
    /// authenticated with stay valid while the row is live.
    ApiKey {
        id: ApiKeyId,
        permissions: &'a Permissions,
    },
}

/// What the locked rows say about the caller.
#[derive(Debug, Clone)]
pub struct Rechecked {
    /// The decision time.
    pub now: Timestamp,
    /// The caller's permissions on the rows read under the locks.
    pub permissions: Permissions,
}

/// Why a guarded write did not start.
#[derive(Debug, thiserror::Error)]
pub enum GuardError {
    /// The session ended or expired, the user is no longer active, or the key is revoked or
    /// expired, on the rows read under the locks: `401`.
    #[error("the caller is no longer authenticated")]
    Unauthenticated,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Begins the guarded transaction of `scope` and takes the organization lock.
pub async fn begin(
    pool: &PgPool,
    scope: &TenantScope,
    guard: Guard<'_>,
) -> Result<TenantTx, GuardError> {
    let mut tx = TenantTx::begin_guarded(pool, scope, guard.lock_timeout).await?;
    repo::organizations::lock(&mut tx).await?;
    Ok(tx)
}

/// Takes the organization lock in a tenant transaction the caller already began, for a principal
/// that has no [`TenantScope`] to begin a guarded one with (an API key). It does what
/// [`TenantTx::begin_guarded`] does that a begun transaction can still take: it bounds the lock
/// waits, and it refuses to go on unless the transaction runs at `READ COMMITTED`, because its
/// first statement could not set that level any more.
pub async fn begin_open(mut tx: TenantTx, guard: Guard<'_>) -> Result<TenantTx, GuardError> {
    let millis = guard.lock_timeout.as_millis().max(1);
    sqlx::query("SELECT set_config('lock_timeout', $1, true)")
        .bind(format!("{millis}ms"))
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?;
    let level: String = sqlx::query_scalar("SELECT current_setting('transaction_isolation')")
        .fetch_one(tx.conn())
        .await
        .map_err(DbError::from)?;
    if level != "read committed" {
        return Err(GuardError::Db(DbError::Query(Box::new(NotReadCommitted))));
    }
    repo::organizations::lock(&mut tx).await?;
    Ok(tx)
}

#[derive(Debug, thiserror::Error)]
#[error("a guarded write needs READ COMMITTED")]
struct NotReadCommitted;

/// Re-reads the caller under the locks (its `users` row, then its `sessions` row, both `FOR
/// SHARE`; or its key row `FOR UPDATE`), then reads the clock.
pub async fn recheck(
    tx: &mut TenantTx,
    caller: Caller<'_>,
    clock: &dyn Clock,
) -> Result<Rechecked, GuardError> {
    match caller {
        Caller::Session {
            user_id,
            session_id,
        } => {
            let standing = repo::users::share_standing(tx, user_id).await?;
            let session = repo::sessions::share_times(tx, session_id).await?;
            let now = clock.now();
            let standing = standing.ok_or(GuardError::Unauthenticated)?;
            if standing.status != Some(UserStatus::Active) {
                return Err(GuardError::Unauthenticated);
            }
            let session = session.ok_or(GuardError::Unauthenticated)?;
            if session.user_id != user_id || session.revoked_or_expired(now) {
                return Err(GuardError::Unauthenticated);
            }
            let role = standing.org_role.ok_or(GuardError::Unauthenticated)?;
            let memberships = repo::memberships::for_user(tx, user_id).await?;
            Ok(Rechecked {
                now,
                permissions: Permissions::for_user(role, &memberships),
            })
        }
        Caller::ApiKey { id, permissions } => {
            let key = repo::api_keys::lock(tx, id).await?;
            let now = clock.now();
            let key = key.ok_or(GuardError::Unauthenticated)?;
            let expired = key
                .expires_at
                .is_some_and(|at| repo::micros(at) <= repo::micros(now));
            if key.revoked_at.is_some() || expired {
                return Err(GuardError::Unauthenticated);
            }
            Ok(Rechecked {
                now,
                permissions: permissions.clone(),
            })
        }
    }
}
