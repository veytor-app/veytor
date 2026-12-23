//! Removing an unconfirmed submission: its credentials, its sendable email, its upload, and the
//! row, in the caller's transaction (career-site-and-fast-apply §§5.7, 7.6).

use jiff::Timestamp;
use uuid::Uuid;

use crate::db::DbError;
use crate::repo::object_deletions::{self, DeletionReason, Due, NewDeletion};
use crate::repo::tenant_sql;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

/// The confirmation email goes before its link, and every credential before the row: the foreign
/// keys do not cascade. A challenge's delivery rows go with the challenge.
const CREDENTIALS: [&str; 4] = [
    "DELETE FROM confirmation_email_outbox
     WHERE /*tenant*/organization_id = $1 AND application_submission_id = $2",
    "DELETE FROM application_confirmation_sessions
     WHERE /*tenant*/organization_id = $1 AND application_submission_id = $2",
    "DELETE FROM portal_links
     WHERE /*tenant*/organization_id = $1 AND application_submission_id = $2",
    "DELETE FROM identity_challenges
     WHERE /*tenant*/organization_id = $1 AND submission_id = $2",
];

const DELETE_ROW: &str = "DELETE FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND id = $2 AND confirmed_at IS NULL
RETURNING upload ->> 'object_key'";

/// Queues the deletion of one stored upload that nothing will reference.
pub(crate) async fn queue_object(
    tx: &mut TenantTx,
    object_key: &str,
    now: Timestamp,
) -> Result<(), DbError> {
    let object_key = ObjectKey::parse(object_key)
        .map_err(|_| DbError::Query("a stored upload has an invalid object key".into()))?;
    let deletion = NewDeletion {
        object_key: &object_key,
        reason: DeletionReason::Disposed,
        erasure_request_id: None,
        due: Due::AtOnce,
    };
    object_deletions::schedule(tx, &deletion, now)
        .await
        .map_err(|error| DbError::Query(error.to_string().into()))?;
    Ok(())
}

/// Deletes every link, session, challenge, and sendable email that names submission `id`.
pub(crate) async fn credentials(tx: &mut TenantTx, id: Uuid) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    for statement in CREDENTIALS {
        sqlx::query(&tenant_sql(statement))
            .bind(organization)
            .bind(id)
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// Deletes the unconfirmed submission `id`, which the caller holds `FOR UPDATE`.
pub(crate) async fn unconfirmed(
    tx: &mut TenantTx,
    id: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    credentials(tx, id).await?;
    let organization = tx.organization_id().as_uuid();
    let object_key: Option<String> = sqlx::query_scalar(&tenant_sql(DELETE_ROW))
        .bind(organization)
        .bind(id)
        .fetch_optional(tx.conn())
        .await?;
    if let Some(object_key) = object_key {
        queue_object(tx, &object_key, now).await?;
    }
    Ok(())
}
