//! The one way a confirmed interview ends, shared by a reschedule and both cancels (interview
//! scheduling spec §7.5 and §7.6).

use jiff::Timestamp;

use super::ScheduledEventCancelReason;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, ScheduledEventId};
use crate::queue::{CalendarSyncInput, CalendarSyncQueue};
use crate::repo;
use crate::tenancy::TenantTx;

/// Cancels the confirmed event `event` for `reason` in the caller's transaction, and starts the
/// delete of its provider event: a new generation with no attempt and no claim, and the sync job.
/// The deadline of an earlier claim stays, so that the delete waits for a create that may still
/// run. An event whose create was never attempted has nothing to delete, so its delete is done
/// at once, as erasure does it.
///
/// Returns `false`, and writes nothing, when the unit has no confirmed event of this ID. The
/// caller holds the lock of the event's link.
pub async fn end_confirmed_event(
    tx: &mut TenantTx,
    queue: &dyn CalendarSyncQueue,
    unit: BusinessUnitId,
    event: ScheduledEventId,
    reason: ScheduledEventCancelReason,
    at: Timestamp,
) -> Result<bool, DbError> {
    if !repo::booking::cancel_event(tx, unit, event, reason, at).await? {
        return Ok(false);
    }
    let input = CalendarSyncInput {
        organization_id: tx.organization_id().as_uuid(),
        event_id: event.as_uuid(),
    };
    queue.enqueue(tx.conn(), &input).await?;
    Ok(true)
}
