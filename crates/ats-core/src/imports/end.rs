//! The one way a batch ends (ADR 0024 A1): the worker, the sweep, a cancel and an erasure.

use jiff::Timestamp;

use super::model::{Batch, BatchFailure, BatchStatus};
use crate::db::DbError;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::imports as store;
use crate::repo::object_deletions::{self, DeletionReason, Due, NewDeletion};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

/// Ends `batch` with the terminal status `to`: the counts, the deletion of the file content
/// (§7.8), the queued deletion of the file and, when a commit ends, `import.finished`. It writes
/// nothing and returns `false` when the batch has already ended, or no longer has the status and
/// mapping revision that `batch` states.
pub async fn finish(
    tx: &mut TenantTx,
    batch: &Batch,
    to: BatchStatus,
    failure: Option<BatchFailure>,
    at: Timestamp,
) -> Result<bool, DbError> {
    let Some(file) = end(tx, batch, to, failure, at).await? else {
        return Ok(false);
    };
    if let Some(object_key) = &file {
        let deletion = NewDeletion {
            object_key,
            reason: DeletionReason::Disposed,
            erasure_request_id: None,
            due: Due::AtOnce,
        };
        object_deletions::schedule(tx, &deletion, at).await?;
    }
    Ok(true)
}

/// [`finish`] without queueing the file, which the caller does. `None` when the batch moved.
pub(super) async fn end(
    tx: &mut TenantTx,
    batch: &Batch,
    to: BatchStatus,
    failure: Option<BatchFailure>,
    at: Timestamp,
) -> Result<Option<Option<ObjectKey>>, DbError> {
    if !to.is_terminal() {
        return Err(DbError::Query(
            "an import can only end in a terminal status".into(),
        ));
    }
    let unit = batch.business_unit_id;
    let Some(current) = store::lock(tx, unit, batch.id).await? else {
        return Ok(None);
    };
    if current.status.is_terminal()
        || current.status != batch.status
        || current.mapping_revision != batch.mapping_revision
    {
        return Ok(None);
    }
    let file = current
        .object_key
        .as_deref()
        .map(ObjectKey::parse)
        .transpose()
        .map_err(|_| DbError::Query("an import batch holds a malformed object key".into()))?;
    let commit = if current.status == BatchStatus::Committing {
        Some(store::commit_summary(tx, unit, batch.id).await?)
    } else {
        None
    };
    let code = failure.map(BatchFailure::code);
    if !store::close(tx, &current, to, code, commit, at).await? {
        return Ok(None);
    }
    if commit.is_some() {
        crate::repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::Import(batch.id),
                event: AuditEvent::ImportFinished {
                    status: to.as_str(),
                },
                trace_id: None,
                occurred_at: at,
            },
        )
        .await?;
    }
    Ok(Some(file))
}
