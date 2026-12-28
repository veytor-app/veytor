//! The interviewer lock (ADR 0023 A4): the transaction advisory lock that every write of a
//! user's preferences or calendar connection takes, and that a booking holds while it re-checks
//! them.

use sha2::{Digest, Sha256};

use crate::db::DbError;
use crate::ids::{OrganizationId, UserId};
use crate::tenancy::TenantTx;

const DOMAIN: &[u8] = b"veytor.interviewer.v1\0";

/// The lock key of one user of one organization.
pub fn interviewer_key(organization_id: OrganizationId, user_id: UserId) -> i64 {
    let digest = Sha256::new()
        .chain_update(DOMAIN)
        .chain_update(organization_id.as_uuid().as_bytes())
        .chain_update(user_id.as_uuid().as_bytes())
        .finalize();
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(first)
}

/// Takes the locks of `users` until the transaction ends, in ascending key order. In the order of
/// ADR 0023 A4 they come after the pool and before the connection row.
pub async fn lock_interviewers(tx: &mut TenantTx, users: &[UserId]) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    let mut keys: Vec<i64> = users
        .iter()
        .map(|user| interviewer_key(organization_id, *user))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    for key in keys {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(key)
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// The shared form for one user, which the calendar sync takes before the event row (A4).
pub async fn lock_interviewer_shared(tx: &mut TenantTx, user: UserId) -> Result<(), DbError> {
    let key = interviewer_key(tx.organization_id(), user);
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(key)
        .execute(tx.conn())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    /// Computed apart from this code, with `sha256sum`.
    const KNOWN_KEY: i64 = -268_120_834_453_011_445;

    #[test]
    fn the_key_is_the_first_eight_bytes_of_the_domain_separated_digest() {
        let organization = OrganizationId::from_uuid(Uuid::from_u128(1));
        let user = UserId::from_uuid(Uuid::from_u128(2));
        assert_eq!(interviewer_key(organization, user), KNOWN_KEY);
        assert_ne!(
            interviewer_key(organization, user),
            interviewer_key(OrganizationId::from_uuid(Uuid::from_u128(2)), user)
        );
    }
}
