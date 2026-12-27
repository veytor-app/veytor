//! `users`, read and changed through the caller's own tenant transaction.

use std::fmt;

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::auth::permissions::BusinessUnitRole;
use crate::auth::{OrgRole, UserStatus};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, UserId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// A user of the caller's organization. `Debug` never shows the email or the name.
#[derive(Clone, PartialEq, Eq)]
pub struct User {
    pub id: UserId,
    /// Trimmed and lowercased. Personal data: never log it.
    pub email: String,
    pub display_name: String,
    pub org_role: OrgRole,
    pub status: UserStatus,
    pub last_sign_in_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl fmt::Debug for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("email", &"[REDACTED]")
            .field("display_name", &"[REDACTED]")
            .field("org_role", &self.org_role)
            .field("status", &self.status)
            .field("last_sign_in_at", &self.last_sign_in_at)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// A user to create. `email` is already normalized and `password_hash` is an Argon2id PHC
/// string.
pub struct NewUser<'a> {
    pub id: UserId,
    pub email: &'a str,
    pub display_name: &'a str,
    pub password_hash: &'a str,
    pub org_role: OrgRole,
    pub created_at: Timestamp,
}

/// How a person can act in one business unit (spec §7.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitAccess {
    /// An owner or admin: every permission in every unit of the organization.
    Organization,
    /// A member with this role in the unit.
    Membership(BusinessUnitRole),
}

/// Inserting a user failed.
#[derive(Debug, thiserror::Error)]
pub enum InsertError {
    /// The organization already has a user with this email.
    #[error("the email is already in use in this organization")]
    EmailTaken,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for InsertError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &err
            && db.constraint() == Some("users_organization_id_email_key")
        {
            return Self::EmailTaken;
        }
        Self::Database(err.into())
    }
}

/// The columns every `SELECT` of a user reads, in the shape [`read`] expects.
macro_rules! columns {
    ($prefix:literal) => {
        concat!(
            $prefix,
            "id, ",
            $prefix,
            "email, ",
            $prefix,
            "display_name, ",
            $prefix,
            "org_role, ",
            $prefix,
            "status,
       (extract(epoch FROM ",
            $prefix,
            "last_sign_in_at) * 1000000)::bigint AS last_sign_in_at,
       (extract(epoch FROM ",
            $prefix,
            "created_at) * 1000000)::bigint AS created_at"
        )
    };
}

const GET: &str = concat!(
    "SELECT ",
    columns!(""),
    "
FROM users
WHERE /*tenant*/organization_id = $1 AND id = $2"
);

const LIST: &str = concat!(
    "SELECT ",
    columns!(""),
    "
FROM users
WHERE /*tenant*/organization_id = $1 AND ($2::text IS NULL OR status = $2)
ORDER BY lower(display_name), id"
);

const RECORD_SIGN_IN: &str = "\
UPDATE users
SET last_sign_in_at = CASE
        WHEN last_sign_in_at > to_timestamp($3::float8 / 1000000) + interval '5 minutes'
        THEN to_timestamp($3::float8 / 1000000)
        ELSE GREATEST(last_sign_in_at, to_timestamp($3::float8 / 1000000))
    END,
    password_hash = COALESCE($4, password_hash)
WHERE /*tenant*/organization_id = $1 AND id = $2";

const COUNT_ACTIVE: &str = "\
SELECT count(*) FROM users WHERE /*tenant*/organization_id = $1 AND status = 'active'";

const EMAIL_TAKEN: &str = "\
SELECT EXISTS (SELECT 1 FROM users WHERE /*tenant*/organization_id = $1 AND email = $2)";

const INSERT: &str = "\
INSERT INTO users (
    id, organization_id, email, display_name, password_hash, org_role, status, last_sign_in_at,
    created_at
) VALUES (
    $2, $1, $3, $4, $5, $6, 'active', to_timestamp($7::float8 / 1000000),
    to_timestamp($7::float8 / 1000000)
)";

const UPDATE: &str = "\
UPDATE users SET display_name = $3, org_role = $4
WHERE /*tenant*/organization_id = $1 AND id = $2";

const SET_STATUS: &str = "\
UPDATE users SET status = $3
WHERE /*tenant*/organization_id = $1 AND id = $2";

const COUNT_ACTIVE_OWNERS: &str = "\
SELECT count(*) FROM users
WHERE /*tenant*/organization_id = $1 AND org_role = 'owner' AND status = 'active'";

const PASSWORD_HASH: &str = "\
SELECT password_hash FROM users
WHERE /*tenant*/organization_id = $1 AND id = $2";

const LOCK_FOR_SIGN_IN: &str = "\
SELECT password_hash, status, org_role FROM users
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR NO KEY UPDATE";

const SHARE_STANDING: &str = "\
SELECT status, org_role FROM users
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR SHARE";

const SET_PASSWORD_HASH: &str = "\
UPDATE users SET password_hash = $3
WHERE /*tenant*/organization_id = $1 AND id = $2";

const MEMBERS_OF_UNIT: &str = concat!(
    "SELECT ",
    columns!("u."),
    ", m.role AS membership_role
FROM users u
LEFT JOIN business_unit_memberships m
    ON /*tenant*/m.organization_id = $1 AND m.business_unit_id = $2
   AND m.user_id = u.id
WHERE /*tenant*/u.organization_id = $1 AND u.status = 'active'
  AND EXISTS (
      SELECT 1 FROM business_units b WHERE /*tenant*/b.organization_id = $1 AND b.id = $2
  )
  AND (u.org_role IN ('owner', 'admin') OR (u.org_role = 'member' AND m.user_id IS NOT NULL))
ORDER BY lower(u.display_name), u.id"
);

/// The queries that address one business unit by its ID: the REL-01 test proves they filter on
/// both the organization and the unit (see [`crate::repo::business_units::UNIT_QUERIES`]).
pub const UNIT_QUERIES: [&str; 1] = [MEMBERS_OF_UNIT];

fn read(row: &PgRow) -> Result<User, DbError> {
    let role: String = row.try_get("org_role")?;
    let status: String = row.try_get("status")?;
    let last_sign_in_at: Option<i64> = row.try_get("last_sign_in_at")?;
    Ok(User {
        id: UserId::from_uuid(row.try_get("id")?),
        email: row.try_get("email")?,
        display_name: row.try_get("display_name")?,
        org_role: OrgRole::parse(&role).ok_or_else(|| unknown("org_role"))?,
        status: UserStatus::parse(&status).ok_or_else(|| unknown("status"))?,
        last_sign_in_at: last_sign_in_at.map(from_micros),
        created_at: from_micros(row.try_get("created_at")?),
    })
}

/// One user of the transaction's organization, or `None` (also for a user of another
/// organization).
pub async fn get(tx: &mut TenantTx, id: UserId) -> Result<Option<User>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(read).transpose()
}

/// The users of the transaction's organization, by name, optionally only those with `status`.
pub async fn list(tx: &mut TenantTx, status: Option<UserStatus>) -> Result<Vec<User>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .bind(status.map(UserStatus::as_str))
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(read).collect()
}

/// Records a successful sign-in at `at` and, when `new_password_hash` is set, replaces the
/// stored hash (a rehash with the current parameters). Returns whether the user was found.
///
/// The later of the stored time and `at` is kept, so that sign-ins that finish in reverse order
/// keep the later one. A stored time more than 5 minutes after `at` is replaced: a server whose
/// clock ran ahead stored it.
pub async fn record_sign_in(
    tx: &mut TenantTx,
    id: UserId,
    at: Timestamp,
    new_password_hash: Option<&str>,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(RECORD_SIGN_IN))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(at))
        .bind(new_password_hash)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Whether the transaction's organization has a user with this (normalized) email, in any
/// status.
pub async fn email_taken(tx: &mut TenantTx, email: &str) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(EMAIL_TAKEN))
        .bind(organization_id.as_uuid())
        .bind(email)
        .fetch_one(tx.conn())
        .await?)
}

/// Creates an active user in the transaction's organization, signed in at `created_at`.
pub async fn insert(tx: &mut TenantTx, user: &NewUser<'_>) -> Result<User, InsertError> {
    let organization_id = tx.organization_id();
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(user.id.as_uuid())
        .bind(user.email)
        .bind(user.display_name)
        .bind(user.password_hash)
        .bind(user.org_role.as_str())
        .bind(micros(user.created_at))
        .execute(tx.conn())
        .await?;
    get(tx, user.id)
        .await?
        .ok_or_else(|| InsertError::Database(unknown("id")))
}

/// Sets a user's display name and organization role. Returns the user after the change, or
/// `None` when the organization has no such user.
pub async fn update(
    tx: &mut TenantTx,
    id: UserId,
    display_name: &str,
    org_role: OrgRole,
) -> Result<Option<User>, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(UPDATE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(display_name)
        .bind(org_role.as_str())
        .execute(tx.conn())
        .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    get(tx, id).await
}

/// Sets a user's status. Returns whether the organization has the user.
pub async fn set_status(
    tx: &mut TenantTx,
    id: UserId,
    status: UserStatus,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(SET_STATUS))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(status.as_str())
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// The organization's seats: its active users (enterprise license spec §6.4).
pub async fn count_active(tx: &mut TenantTx) -> Result<i64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(COUNT_ACTIVE))
        .bind(organization_id.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// How many active owners the transaction's organization has.
pub async fn count_active_owners(tx: &mut TenantTx) -> Result<i64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(COUNT_ACTIVE_OWNERS))
        .bind(organization_id.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// A user's stored password hash: `None` without such a user, `Some(None)` before the user set
/// a password.
pub async fn password_hash(
    tx: &mut TenantTx,
    id: UserId,
) -> Result<Option<Option<String>>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(PASSWORD_HASH))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

/// A user's row as sign-in reads it under the row lock. A status or role this build does not
/// know reads as `None`.
#[derive(Clone, PartialEq, Eq)]
pub struct SignInRow {
    pub password_hash: Option<String>,
    pub status: Option<UserStatus>,
    pub org_role: Option<OrgRole>,
}

impl fmt::Debug for SignInRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInRow")
            .field(
                "password_hash",
                &self.password_hash.as_ref().map(|_| "[REDACTED]"),
            )
            .field("status", &self.status)
            .field("org_role", &self.org_role)
            .finish()
    }
}

/// Locks a user's row `FOR NO KEY UPDATE` until the transaction ends and reads its password
/// hash, status, and role: `None` without such a user in the transaction's organization.
///
/// Sign-in takes this lock before it stores a session, so a password change, a reset, a
/// deactivation, or a role change of the user either commits first (and this read sees it) or
/// waits until the sign-in commits. A password change takes the same lock in its write
/// transaction, before it writes the new hash, and rechecks the verified hash and the user's
/// status under it ([`may_change_password`]), so a reset confirmation or a deactivation that
/// committed between its verification and its write is seen and refuses the change. It is
/// `FOR NO KEY UPDATE` rather than `FOR SHARE` because the same transaction then updates the
/// row ([`record_sign_in`]): two sign-ins of one user holding `FOR SHARE` would each wait for
/// the other's lock to update it. It does not conflict with the `FOR KEY SHARE` that inserting
/// a session takes on the row through its foreign key.
pub async fn lock_for_sign_in(tx: &mut TenantTx, id: UserId) -> Result<Option<SignInRow>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(LOCK_FOR_SIGN_IN))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    let role: String = row.try_get("org_role")?;
    Ok(Some(SignInRow {
        password_hash: row.try_get("password_hash")?,
        status: UserStatus::parse(&status),
        org_role: OrgRole::parse(&role),
    }))
}

/// Whether a password change may write: the user row read under its lock exists, the user is
/// active, and the stored hash is still the one the current password was verified against.
///
/// A hash that changed for any reason refuses the change, also a rehash of the same password
/// by a concurrent sign-in: the user tries the change again. The caller checks the initiating
/// session under the same lock before it writes.
pub fn may_change_password(verified_hash: Option<&str>, locked: Option<&SignInRow>) -> bool {
    match locked {
        Some(SignInRow {
            password_hash: Some(hash),
            status: Some(UserStatus::Active),
            ..
        }) => verified_hash == Some(hash.as_str()),
        _ => false,
    }
}

/// A user's status and organization role, read with the row locked `FOR SHARE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    pub status: Option<UserStatus>,
    pub org_role: Option<OrgRole>,
}

/// Locks a user's row `FOR SHARE` until the transaction ends and reads its status and role:
/// `None` without such a user in the transaction's organization.
///
/// A key write takes it on its caller (ADR 0007 §1): every write that ends the caller's sessions
/// or changes the caller's role updates this row, and its `FOR NO KEY UPDATE` conflicts with
/// `FOR SHARE`, so that write either committed before this read or waits until the transaction
/// ends.
pub async fn share_standing(tx: &mut TenantTx, id: UserId) -> Result<Option<Standing>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(SHARE_STANDING))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    let role: String = row.try_get("org_role")?;
    Ok(Some(Standing {
        status: UserStatus::parse(&status),
        org_role: OrgRole::parse(&role),
    }))
}

/// Replaces a user's password hash. Returns whether the organization has the user.
pub async fn set_password_hash(tx: &mut TenantTx, id: UserId, hash: &str) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(SET_PASSWORD_HASH))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(hash)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// The active people who can act in one unit of the transaction's organization (spec §7.6):
/// owners and admins, and members with a membership there. By name. Empty when the
/// organization has no such unit.
pub async fn members_of_unit(
    tx: &mut TenantTx,
    business_unit_id: BusinessUnitId,
) -> Result<Vec<(User, UnitAccess)>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(MEMBERS_OF_UNIT))
        .bind(organization_id.as_uuid())
        .bind(business_unit_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            let user = read(row)?;
            let membership: Option<String> = row.try_get("membership_role")?;
            let access = match user.org_role {
                OrgRole::Owner | OrgRole::Admin => UnitAccess::Organization,
                OrgRole::Member => UnitAccess::Membership(
                    membership
                        .as_deref()
                        .and_then(BusinessUnitRole::parse)
                        .ok_or_else(|| unknown("membership role"))?,
                ),
            };
            Ok((user, access))
        })
        .collect()
}

/// A stored value outside its column's `CHECK` constraint: the schema and the code disagree.
#[derive(Debug, thiserror::Error)]
#[error("users.{0} holds a value this build does not know")]
pub(crate) struct UnknownValue(pub(crate) &'static str);

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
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

    fn hash() -> impl Strategy<Value = Option<String>> {
        prop::option::of(prop_oneof![Just("verified".to_owned()), "[a-z$=,]{0,12}"])
    }

    proptest! {
        /// A password change may write exactly when the locked row exists, is active, and
        /// holds the very hash that was verified; the role never decides, and a user with no
        /// stored hash never matches.
        #[test]
        fn a_change_may_write_only_on_the_verified_hash_of_an_active_user(
            exists in any::<bool>(),
            verified_hash in hash(),
            stored_hash in hash(),
            status in status(),
            org_role in prop_oneof![
                Just(None),
                Just(Some(OrgRole::Owner)),
                Just(Some(OrgRole::Admin)),
                Just(Some(OrgRole::Member)),
            ],
        ) {
            let row = SignInRow {
                password_hash: stored_hash.clone(),
                status,
                org_role,
            };
            let locked = exists.then_some(&row);
            let expected = exists
                && stored_hash.is_some()
                && verified_hash == stored_hash
                && status == Some(UserStatus::Active);
            prop_assert_eq!(
                may_change_password(verified_hash.as_deref(), locked),
                expected
            );
        }
    }
}
