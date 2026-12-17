//! Password sign-in (spec §7.3, ADR 0003 §2-§3).
//!
//! 1. Login throttling reserves one failure for the (slug, email) pair and the client IP; when
//!    either is full the attempt stops with [`SignInError::RateLimited`] before any lookup or
//!    verification.
//! 2. System scope looks the account up by organization slug and email.
//! 3. One Argon2id verification runs: against the stored hash, or the dummy hash when the
//!    organization or user does not exist or has no password. A second one runs only after
//!    step 5 found another hash for an active user (below).
//! 4. Unknown slug, unknown email, wrong password, deactivated user, and user without a password
//!    all end in the same [`SignInError::InvalidCredentials`], and keep their reservation as a
//!    failure.
//! 5. On success a tenant transaction locks the organization's row `FOR KEY SHARE`, then the
//!    user's row, and reads it again
//!    ([`may_start`]): when the user is no longer active the sign-in ends in the same
//!    [`SignInError::InvalidCredentials`] and stores nothing. When the hash is no longer the one
//!    just verified (a password reset or change, or a rehash of the same password by a
//!    concurrent sign-in, committed meanwhile), the transaction rolls back and the attempt
//!    retries once under the same throttle reservation: it reads the account, verifies the
//!    password against the current hash outside the transaction, and compares it again under
//!    the lock. A correct password survives a concurrent rehash; a changed password fails the
//!    verification; a second change refuses. Otherwise it stores the new session
//!    with the role read under the lock, records the sign-in, and replaces a hash with weaker
//!    parameters; the pair's failures are cleared. A reset or deactivation that commits while
//!    the transaction holds the lock waits for it, and then ends the new session too.

use std::net::IpAddr;
use std::sync::Arc;

use jiff::Timestamp;
use sqlx::{PgPool, Row};

use crate::auth::password::PasswordHasher;
use crate::auth::sessions::{SessionPrincipal, SessionToken, StaffPrincipal, expiries};
use crate::auth::throttle::{AttemptKeys, LoginThrottle, ThrottleLimit};
use crate::auth::validate::{normalize_email, normalize_slug};
use crate::auth::{OrgRole, SessionSettings, UserStatus};
use crate::db::DbError;
use crate::ids::{OrganizationId, SessionId, UserId};
use crate::repo;
use crate::repo::sessions::NewSession;
use crate::repo::users::SignInRow;
use crate::secret::Secret;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// A sign-in attempt. The password never leaves its [`Secret`].
#[derive(Debug)]
pub struct SignInAttempt {
    pub organization_slug: String,
    pub email: String,
    pub password: Secret<String>,
    pub client_ip: IpAddr,
}

/// Why a sign-in failed. Carries IDs only, safe to log.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// One outcome for every credential failure. The IDs are known only for the cases where the
    /// organization or user exists; they are for the server log, never for the response.
    #[error("invalid credentials")]
    InvalidCredentials {
        organization_id: Option<OrganizationId>,
        user_id: Option<UserId>,
    },
    /// Too many failed attempts in this window. The password was not verified.
    #[error("too many sign-in attempts")]
    RateLimited {
        limit: ThrottleLimit,
        retry_after: std::time::Duration,
    },
    #[error("hashing the password failed")]
    Hashing,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// A successful sign-in: the new session's token (for the cookie only) and its principal.
#[derive(Debug)]
pub struct SignedIn {
    pub token: SessionToken,
    pub principal: SessionPrincipal,
    pub staff_principal: Option<StaffPrincipal>,
    /// Whether the stored hash was replaced with one at the current parameters.
    pub rehashed: bool,
}

/// What sign-in needs from the API's state.
#[derive(Debug, Clone)]
pub struct SignInService {
    pool: PgPool,
    throttle: LoginThrottle,
    passwords: Arc<dyn PasswordHasher>,
    sessions: SessionSettings,
}

/// The account a slug and email name, read in system scope.
struct Account {
    organization_id: OrganizationId,
    user_id: Option<UserId>,
    password_hash: Option<String>,
    status: Option<UserStatus>,
    org_role: Option<OrgRole>,
}

const FIND_ACCOUNT: &str = "\
SELECT o.id AS organization_id, u.id AS user_id, u.password_hash, u.status, u.org_role
FROM organizations o
LEFT JOIN users u ON u.organization_id = o.id AND u.email = $2
WHERE o.slug = $1";

impl SignInService {
    pub fn new(
        pool: PgPool,
        passwords: Arc<dyn PasswordHasher>,
        sessions: SessionSettings,
    ) -> Self {
        Self {
            throttle: LoginThrottle::new(pool.clone()),
            pool,
            passwords,
            sessions,
        }
    }

    /// Signs in at `now`.
    pub async fn sign_in(
        &self,
        attempt: SignInAttempt,
        now: Timestamp,
    ) -> Result<SignedIn, SignInError> {
        let slug = normalize_slug(&attempt.organization_slug);
        let email = normalize_email(&attempt.email);
        let keys = AttemptKeys::new(&slug, &email, attempt.client_ip);
        let reservation = match self.throttle.reserve(keys, now).await? {
            Ok(reservation) => reservation,
            Err(throttled) => {
                return Err(SignInError::RateLimited {
                    limit: throttled.limit,
                    retry_after: throttled.retry_after,
                });
            }
        };

        let mut password = attempt.password;
        let mut retried = false;
        // One pass, or two when the hash changed under the user row lock: the retry reads the
        // account again and verifies the current hash, so a concurrent rehash of the same
        // password does not refuse a correct password. The reservation is the one of the
        // attempt; it is settled once, below, or stays charged as a failure.
        let (organization_id, user_id, started, rehashed) = loop {
            let account = find_account(&self.pool, &slug, &email).await?;
            let stored = account.as_ref().and_then(|a| a.password_hash.clone());
            let passwords = self.passwords.clone();
            let (verification, returned) = tokio::task::spawn_blocking(move || {
                let verification = passwords.verify(password.expose(), stored.as_deref());
                (verification, password)
            })
            .await
            .map_err(|_| SignInError::Hashing)?;
            password = returned;

            let (organization_id, user_id, verified_hash) = match account {
                Some(Account {
                    organization_id,
                    user_id: Some(user_id),
                    password_hash: Some(verified_hash),
                    status: Some(UserStatus::Active),
                    org_role: Some(_),
                }) if verification.matched => (organization_id, user_id, verified_hash),
                other => {
                    return Err(SignInError::InvalidCredentials {
                        organization_id: other.as_ref().map(|a| a.organization_id),
                        user_id: other.and_then(|a| a.user_id),
                    });
                }
            };

            // Replace a hash with weaker parameters while the password is at hand. A failed
            // rehash does not fail the sign-in: the stored hash still works.
            let new_hash = if verification.needs_rehash {
                let passwords = self.passwords.clone();
                let (hashed, returned) = tokio::task::spawn_blocking(move || {
                    (passwords.hash(password.expose()).ok(), password)
                })
                .await
                .map_err(|_| SignInError::Hashing)?;
                password = returned;
                hashed
            } else {
                None
            };

            let scope = TenantScope::new(organization_id);
            match start_session(
                &self.pool,
                scope,
                user_id,
                &verified_hash,
                now,
                &self.sessions,
                new_hash.as_deref(),
            )
            .await?
            {
                Start::Started(started) => {
                    break (organization_id, user_id, started, new_hash.is_some());
                }
                Start::HashChanged if !retried => retried = true,
                Start::HashChanged | Start::Refused => {
                    return Err(SignInError::InvalidCredentials {
                        organization_id: Some(organization_id),
                        user_id: Some(user_id),
                    });
                }
            }
        };
        self.throttle.succeeded(reservation).await?;
        let principal = SessionPrincipal::new(
            TenantScope::new(organization_id),
            started.session_id,
            user_id,
            started.org_role,
        );
        let staff_principal = Some(StaffPrincipal::new(&principal));
        Ok(SignedIn {
            token: started.token,
            principal,
            staff_principal,
            rehashed,
        })
    }
}

/// A session stored by [`start_session`].
struct StartedSession {
    token: SessionToken,
    session_id: SessionId,
    org_role: OrgRole,
}

/// What [`start_session`] did.
enum Start {
    Started(StartedSession),
    /// The user is gone, not active, or has no password: the sign-in fails.
    Refused,
    /// The user is active but holds another hash than the one verified, for example after a
    /// concurrent sign-in rehashed the same password. Nothing was stored.
    HashChanged,
}

/// System scope: the organization of `slug` and, if it has one, its user with `email`.
async fn find_account(pool: &PgPool, slug: &str, email: &str) -> Result<Option<Account>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(FIND_ACCOUNT)
        .bind(slug)
        .bind(email)
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let user_id: Option<uuid::Uuid> = row.try_get("user_id")?;
    let status: Option<String> = row.try_get("status")?;
    let role: Option<String> = row.try_get("org_role")?;
    Ok(Some(Account {
        organization_id: OrganizationId::from_uuid(row.try_get("organization_id")?),
        user_id: user_id.map(UserId::from_uuid),
        password_hash: row.try_get("password_hash")?,
        status: status.as_deref().and_then(UserStatus::parse),
        org_role: role.as_deref().and_then(OrgRole::parse),
    }))
}

/// What the user's row, as read under its lock, allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    /// The session starts, with the locked row's role.
    Start(OrgRole),
    /// The user is active with a password, but the hash is not the one the password was
    /// verified against. The password may still be right: a concurrent rehash writes a new
    /// salted hash of the same password, so the sign-in verifies the current hash once more.
    HashChanged,
    /// The user is gone, not active, or has no password or role.
    Refuse,
}

/// Decides, on the user's row as read under its lock, whether the session starts. A password
/// reset or change that committed meanwhile also shows as [`Gate::HashChanged`]; the retry
/// verifies the password against the new hash and fails there.
pub(crate) fn may_start(verified_hash: &str, locked: Option<&SignInRow>) -> Gate {
    match locked {
        Some(SignInRow {
            password_hash: Some(hash),
            status: Some(UserStatus::Active),
            org_role: Some(role),
        }) if hash == verified_hash => Gate::Start(*role),
        Some(SignInRow {
            password_hash: Some(_),
            status: Some(UserStatus::Active),
            org_role: Some(_),
        }) => Gate::HashChanged,
        _ => Gate::Refuse,
    }
}

/// Stores the session of a successful sign-in in the user's own tenant transaction, after
/// locking the organization's row and then the user's row, and checking the user again
/// ([`may_start`]). Nothing is written when the check refuses the session or finds another
/// hash.
async fn start_session(
    pool: &PgPool,
    scope: TenantScope,
    user_id: UserId,
    verified_hash: &str,
    now: Timestamp,
    settings: &SessionSettings,
    new_hash: Option<&str>,
) -> Result<Start, DbError> {
    let token = SessionToken::generate();
    let (idle_expires_at, absolute_expires_at) = expiries(now, now, settings);
    let session = NewSession {
        id: SessionId::new(),
        user_id,
        token_hash: token.hash(),
        created_at: now,
        idle_expires_at,
        absolute_expires_at,
    };
    let mut tx = TenantTx::begin(pool, &scope).await?;
    // The organization row before the user row, the order of the team writers (deactivation,
    // role change), which lock it and then update the user. Their lock is `FOR NO KEY UPDATE`
    // (ADR 0007 §1), which this `FOR KEY SHARE` does not wait for; a stronger holder would make
    // it wait here, before it holds the user row that holder goes on to update.
    if !repo::organizations::key_share(&mut tx).await? {
        return Ok(Start::Refused);
    }
    let locked = repo::users::lock_for_sign_in(&mut tx, user_id).await?;
    let org_role = match may_start(verified_hash, locked.as_ref()) {
        Gate::Start(org_role) => org_role,
        Gate::HashChanged => return Ok(Start::HashChanged),
        Gate::Refuse => return Ok(Start::Refused),
    };
    repo::sessions::create(&mut tx, &session).await?;
    repo::users::record_sign_in(&mut tx, user_id, now, new_hash).await?;
    tx.commit().await?;
    Ok(Start::Started(StartedSession {
        token,
        session_id: session.id,
        org_role,
    }))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn status() -> impl Strategy<Value = Option<UserStatus>> {
        prop_oneof![
            Just(None),
            Just(Some(UserStatus::Active)),
            Just(Some(UserStatus::Deactivated)),
        ]
    }

    fn role() -> impl Strategy<Value = Option<OrgRole>> {
        prop_oneof![
            Just(None),
            Just(Some(OrgRole::Owner)),
            Just(Some(OrgRole::Admin)),
            Just(Some(OrgRole::Member)),
        ]
    }

    fn hash() -> impl Strategy<Value = Option<String>> {
        prop::option::of(prop_oneof![Just("verified".to_owned()), "[a-z$=,]{0,12}"])
    }

    proptest! {
        /// A session starts exactly when the locked row exists, is active, has a known role,
        /// and holds the very hash that was verified; it then gets the locked row's role. An
        /// active row with another hash asks for one retry; any other row is refused.
        #[test]
        fn a_session_starts_only_on_the_verified_hash_of_an_active_user(
            exists in any::<bool>(),
            password_hash in hash(),
            status in status(),
            org_role in role(),
        ) {
            let row = SignInRow { password_hash: password_hash.clone(), status, org_role };
            let locked = exists.then_some(&row);
            let active = exists && status == Some(UserStatus::Active) && org_role.is_some();
            let expected = match (active, password_hash.as_deref(), org_role) {
                (true, Some("verified"), Some(role)) => Gate::Start(role),
                (true, Some(_), _) => Gate::HashChanged,
                _ => Gate::Refuse,
            };
            prop_assert_eq!(may_start("verified", locked), expected);
        }
    }
}
