//! The user-keyed authorization advisory locks (ADR 0014 A1).
//!
//! Session revocation and every other write that reduces a user's authorization
//! serialize with a staff erasure's final phase on an advisory lock keyed by the
//! user, in its own namespace, held until the transaction commits. Writers take
//! the exclusive form as their first lock; the erasure's final phase takes the
//! shared form (its use belongs to the erasure slice, not this module). A writer
//! that touches several users locks them in ascending user ID order.

use sha2::{Digest, Sha256};

use crate::db::DbError;
use crate::ids::UserId;
use crate::tenancy::TenantTx;

/// The lock key of `user_id` in the authorization namespace: SHA-256 over the
/// domain prefix and the user ID's bytes, first eight bytes as a big-endian
/// `i64`. A collision between two users would only serialize them against each
/// other; it cannot grant a lock that should not be held.
fn authorization_key(user_id: UserId) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.authorization.v1\0");
    hasher.update(user_id.as_uuid().as_bytes());
    let digest = hasher.finalize();
    i64::from_be_bytes(digest[..8].try_into().expect("eight bytes"))
}

/// Takes the exclusive authorization lock of `user_id` until the transaction
/// commits. Every writer that revokes or reduces the user's authorization
/// (sign-out, session revocation, deactivation, removal, a role change,
/// password change, password reset confirmation) takes it as its first lock,
/// before any organization or user row lock. A password reset request takes it too.
pub async fn lock_user(tx: &mut TenantTx, user_id: UserId) -> Result<(), DbError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(authorization_key(user_id))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Takes the exclusive authorization locks of several users until the
/// transaction commits, in ascending user ID order (duplicates once), so two
/// writers touching the same set cannot deadlock on the lock order.
pub async fn lock_users(tx: &mut TenantTx, user_ids: &[UserId]) -> Result<(), DbError> {
    let mut ids: Vec<UserId> = user_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    for user_id in ids {
        lock_user(tx, user_id).await?;
    }
    Ok(())
}

/// Takes the shared authorization lock of `user_id` until the transaction
/// commits: the form an erasure's final phase takes, so it serializes with the
/// exclusive writers above (a waiting exclusive request is queued ahead of a
/// later shared one) but not with another final phase of the same user.
pub async fn share_user(tx: &mut TenantTx, user_id: UserId) -> Result<(), DbError> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(authorization_key(user_id))
        .execute(tx.conn())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stable_and_separate_users() {
        let a = UserId::new();
        let b = UserId::new();
        assert_eq!(authorization_key(a), authorization_key(a));
        assert_ne!(authorization_key(a), authorization_key(b));
    }
}
