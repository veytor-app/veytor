//! The number lock (ADR 0010 section 5, **Enrollment**, and section 9): a transaction-scoped
//! advisory lock per (organization, phone) that every write which adds, changes or clears a phone
//! takes, as the last lock of the transaction.
//!
//! A transaction that needs several number locks (a retention batch erases up to 100 candidates)
//! takes the candidate row locks first and then the number locks in ascending key order, so two
//! batches that share two numbers across units cannot each hold one and wait for the other.

use crate::candidates::identity::{Digest, DigestKeys, ProofKind};
use crate::db::DbError;
use crate::tenancy::TenantTx;

/// The advisory-lock key of a number's keyed digest: its first 8 bytes.
pub fn key_of(digest: &Digest) -> i64 {
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest.as_bytes()[..8]);
    i64::from_be_bytes(first)
}

/// The advisory-lock keys of `phones` (normalized E.164 numbers) of the transaction's
/// organization, ascending and without repeats. The key is the first 8 bytes of the number's keyed
/// digest, so it names no number and two organizations do not share one.
pub fn lock_keys<'a>(
    keys: &DigestKeys,
    organization: crate::ids::OrganizationId,
    phones: impl IntoIterator<Item = &'a str>,
) -> Vec<i64> {
    let mut lock_keys: Vec<i64> = phones
        .into_iter()
        .map(|phone| key_of(&keys.proof_key_digest(organization, ProofKind::Phone, phone)))
        .collect();
    lock_keys.sort_unstable();
    lock_keys.dedup();
    lock_keys
}

/// Takes the number lock of every phone in `phones`, exclusive, in ascending key order. The
/// caller already holds its candidate locks.
pub async fn lock<'a>(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    phones: impl IntoIterator<Item = &'a str>,
) -> Result<(), DbError> {
    for key in lock_keys(keys, tx.organization_id(), phones) {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(key)
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// Takes the shared number lock of one phone: a write that only reads who holds the number, such
/// as the draw of a proof's order. The caller already holds its candidate lock.
pub async fn lock_shared(tx: &mut TenantTx, keys: &DigestKeys, phone: &str) -> Result<(), DbError> {
    for key in lock_keys(keys, tx.organization_id(), [phone]) {
        sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(key)
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}
