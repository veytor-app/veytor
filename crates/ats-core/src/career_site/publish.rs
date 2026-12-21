//! The publish rule (spec §7.5): what a publish does, given what is published now.

use jiff::Timestamp;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CareerSiteRevisionId};
use crate::privacy::audit::{Actor, AuditEvent, Subject, TraceId};
use crate::repo::audit_logs::{self, NewAuditEntry};
use crate::repo::business_units;
use crate::repo::career_site_revisions::{self as revisions, StoredRevision};
use crate::tenancy::TenantTx;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishDecision {
    /// Archive the current revision, if any, and publish the target.
    Replace {
        previous: Option<CareerSiteRevisionId>,
    },
    /// The target is already live: nothing changes.
    AlreadyPublished,
    /// Another publish came first.
    Conflict {
        current: Option<CareerSiteRevisionId>,
    },
}

/// Publishing the live revision again succeeds, so a retried request is safe.
pub fn decide(
    current: Option<CareerSiteRevisionId>,
    expected: Option<CareerSiteRevisionId>,
    target: CareerSiteRevisionId,
) -> PublishDecision {
    if current == Some(target) {
        PublishDecision::AlreadyPublished
    } else if current != expected {
        PublishDecision::Conflict { current }
    } else {
        PublishDecision::Replace { previous: current }
    }
}

/// One publish request.
pub struct Publish {
    pub unit: BusinessUnitId,
    pub target: CareerSiteRevisionId,
    pub expected: Option<CareerSiteRevisionId>,
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

pub enum PublishOutcome {
    /// The target is live, whether this call published it or it already was.
    Published(Box<StoredRevision>),
    /// The unit has no such revision.
    NotFound,
    /// The unit has no slug, so it has no public address yet.
    SlugMissing,
    /// Another publish came first.
    Conflict {
        current: Option<CareerSiteRevisionId>,
    },
}

/// Publishes a revision in the caller's transaction (spec §7.5), which the caller commits. The
/// unit's row lock serializes the publishes of one unit.
pub async fn publish(tx: &mut TenantTx, request: Publish) -> Result<PublishOutcome, DbError> {
    let unit = request.unit;
    if business_units::get_for_update(tx, unit).await?.is_none() {
        return Ok(PublishOutcome::NotFound);
    }
    let Some(target) = revisions::get(tx, unit, request.target).await? else {
        return Ok(PublishOutcome::NotFound);
    };
    if business_units::career_site_slug(tx, unit).await?.is_none() {
        return Ok(PublishOutcome::SlugMissing);
    }
    let current = revisions::published_id(tx, unit).await?;
    let previous = match decide(current, request.expected, request.target) {
        PublishDecision::AlreadyPublished => {
            return Ok(PublishOutcome::Published(Box::new(target)));
        }
        PublishDecision::Conflict { current } => return Ok(PublishOutcome::Conflict { current }),
        PublishDecision::Replace { previous } => previous,
    };
    if let Some(previous) = previous {
        revisions::archive(tx, unit, previous).await?;
    }
    if !revisions::publish(tx, unit, request.target, request.at).await? {
        return Ok(PublishOutcome::NotFound);
    }
    audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: request.actor,
            subject: Subject::BusinessUnit(unit),
            event: AuditEvent::CareerSitePublished {
                revision_id: request.target,
                previous_revision_id: previous,
            },
            trace_id: request.trace_id,
            occurred_at: request.at,
        },
    )
    .await?;
    Ok(match revisions::get(tx, unit, request.target).await? {
        Some(published) => PublishOutcome::Published(Box::new(published)),
        None => PublishOutcome::NotFound,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_publish_replaces_only_the_revision_it_expected() {
        let [a, b] = [CareerSiteRevisionId::new(), CareerSiteRevisionId::new()];
        assert_eq!(
            decide(None, None, a),
            PublishDecision::Replace { previous: None }
        );
        assert_eq!(
            decide(Some(a), Some(a), b),
            PublishDecision::Replace { previous: Some(a) }
        );
        assert_eq!(
            decide(Some(a), None, b),
            PublishDecision::Conflict { current: Some(a) }
        );
        assert_eq!(
            decide(None, Some(a), b),
            PublishDecision::Conflict { current: None }
        );
        assert_eq!(decide(Some(a), None, a), PublishDecision::AlreadyPublished);
    }
}
