//! The caller of a guarded team write (spec §6.2, §7.5; ADR 0007 §1 and §2).
//!
//! Every write of §7.5 that takes the organization lock re-reads its caller's credential on the
//! stored rows once it holds that lock, and decides on what it reads, never on the permissions
//! the request was authenticated with: a session that ended, a caller demoted or deactivated, or
//! a key that was revoked while the request waited never completes the write.
//!
//! [`recheck`] takes the locks of ADR 0007 §1 for the caller, in order (the organization row is
//! already held): for a session its `users` row and its `sessions` row (`FOR SHARE`); for a key
//! its `api_keys` row (`FOR SHARE`). It then reads the clock, which is the decision time: expiry
//! is judged on that reading, after the last lock.

use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::ai::Clock;
use crate::auth::api_keys::ApiKeyPrincipal;
use crate::auth::permissions::{OrgPermission, Permissions};
use crate::auth::sessions::SessionPrincipal;
use crate::auth::{OrgRole, UserStatus};
use crate::db::DbError;
use crate::ids::{ApiKeyId, UserId};
use crate::repo;
use crate::tenancy::TenantTx;

/// The credential that authenticated a request.
#[derive(Debug, Clone)]
pub enum Caller {
    Session(SessionPrincipal),
    ApiKey(ApiKeyPrincipal),
}

/// Who acts, as the audit events name it (spec §4, §7.5): a user, or a key and no user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    User(UserId),
    ApiKey(ApiKeyId),
}

/// A caller whose credential was re-read under the locks and found valid at `now`.
#[derive(Debug, Clone)]
pub struct Standing {
    /// The decision time: read after the last lock.
    pub now: Timestamp,
    pub actor: Actor,
    /// The user an invitation records as `invited_by`: the signed-in user, or for a key its
    /// creator, as audit metadata only.
    pub responsible_user: UserId,
    permissions: Permissions,
}

impl Standing {
    pub fn is_api_key(&self) -> bool {
        matches!(self.actor, Actor::ApiKey(_))
    }

    /// Whether the caller, on the rows just read, holds `permission`.
    pub fn has(&self, permission: OrgPermission) -> bool {
        self.permissions.has(permission)
    }
}

/// Why the caller's credential no longer lets the write through.
#[derive(Debug, thiserror::Error)]
pub enum CallerError {
    /// The session ended or expired, the user is gone or deactivated, or the key is revoked,
    /// expired or outside §5.5: `401`.
    #[error("the caller is no longer authenticated")]
    Unauthenticated,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for CallerError {
    fn from(err: sqlx::Error) -> Self {
        Self::Db(err.into())
    }
}

/// Re-reads `caller` under the locks (see the module), then the clock.
pub async fn recheck(
    tx: &mut TenantTx,
    caller: &Caller,
    clock: &dyn Clock,
) -> Result<Standing, CallerError> {
    match caller {
        Caller::Session(session) => {
            let standing = repo::users::share_standing(tx, session.user_id()).await?;
            let times = repo::sessions::share_times(tx, session.session_id()).await?;
            let now = clock.now();
            let standing = standing.ok_or(CallerError::Unauthenticated)?;
            if standing.status != Some(UserStatus::Active) {
                return Err(CallerError::Unauthenticated);
            }
            let times = times.ok_or(CallerError::Unauthenticated)?;
            if times.user_id != session.user_id() || times.revoked_or_expired(now) {
                return Err(CallerError::Unauthenticated);
            }
            let role: OrgRole = standing.org_role.ok_or(CallerError::Unauthenticated)?;
            Ok(Standing {
                now,
                actor: Actor::User(session.user_id()),
                responsible_user: session.user_id(),
                // The organization permissions depend on the role alone (§6.2).
                permissions: Permissions::for_user(role, &BTreeMap::new()),
            })
        }
        Caller::ApiKey(key) => {
            let stored = repo::api_keys::share(tx, key.api_key_id).await?;
            let now = clock.now();
            let stored = stored.ok_or(CallerError::Unauthenticated)?;
            let expired = stored.expires_at.is_some_and(|at| now >= at);
            if stored.revoked_at.is_some() || expired {
                return Err(CallerError::Unauthenticated);
            }
            let grant = stored
                .grant
                .supported()
                .ok_or(CallerError::Unauthenticated)?;
            Ok(Standing {
                now,
                actor: Actor::ApiKey(key.api_key_id),
                responsible_user: stored.created_by,
                permissions: Permissions::for_api_key(&grant),
            })
        }
    }
}
