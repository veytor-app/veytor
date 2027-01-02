//! The one-click decision of a person on a cluster (analytics and spam spec §8.6, ADR 0021 A4).
//! This is the only place in the spam module that moves an application.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, PipelineStageId, SpamClusterId, UserId};
use crate::pipeline::applications::ApplicationError;
use crate::pipeline::automations::StageEntryDispatch;
use crate::pipeline::bulk::{self, BulkItem, BulkMove, BulkMoveRefusal};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo::candidates::CreatedBy;
use crate::repo::spam_clusters::{self as repo, ClusterRow, NewReview};
use crate::spam::model::{ClusterStatus, ReviewDecision};
use crate::tenancy::TenantTx;

/// A member the reviewer selected, as they saw it.
pub struct Selection {
    pub application: ApplicationId,
    pub from_stage: PipelineStageId,
    pub expected_revision: i64,
}

pub struct Review {
    pub cluster: SpamClusterId,
    pub decision: ReviewDecision,
    /// The cluster revision the reviewer saw.
    pub revision: i32,
    pub reject: Vec<Selection>,
    pub reviewed_by: UserId,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

pub struct Reviewed {
    pub cluster: ClusterRow,
    pub rejected: Vec<ApplicationId>,
    /// Every other member, whether the reviewer saw it or not.
    pub kept: Vec<ApplicationId>,
    pub bulk_move_ids: Vec<Uuid>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("spam cluster not found")]
    NotFound,
    /// `dismiss` selects nobody; `confirm_spam` selects 1 to 500 distinct members.
    #[error("invalid selection")]
    InvalidSelection,
    #[error("a selected application is not a member")]
    NotAMember,
    #[error("the cluster was already reviewed")]
    Reviewed,
    #[error("the cluster changed")]
    Changed { revision: i32 },
    /// The pipeline refused the move; nothing may be committed.
    #[error(transparent)]
    Move(#[from] BulkMoveRefusal),
}

impl From<ApplicationError> for ReviewError {
    fn from(error: ApplicationError) -> Self {
        Self::Move(error.into())
    }
}

/// Reviews a cluster in the caller's transaction, which it must roll back on any error.
///
/// Locks: the members' candidates, their applications, the cluster, then the target stages
/// (ADR 0021 A3).
pub async fn review(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Review,
    queue: &dyn StageEntryDispatch,
) -> Result<Reviewed, ReviewError> {
    let selected: BTreeMap<_, _> = input
        .reject
        .iter()
        .map(|selection| (selection.application.as_uuid(), selection))
        .collect();
    let size_is_allowed = match input.decision {
        ReviewDecision::Dismiss => input.reject.is_empty(),
        ReviewDecision::ConfirmSpam => (1..=bulk::MAX_ITEMS).contains(&input.reject.len()),
    };
    if !size_is_allowed || selected.len() != input.reject.len() {
        return Err(ReviewError::InvalidSelection);
    }
    let ids: Vec<_> = selected.keys().copied().collect();

    // Every member is locked, not only the selection: the review writes each member's row a
    // second time in one transaction (its status, then its outcome), so PostgreSQL checks the
    // row's application key again and locks that application. Taken after the cluster, that
    // lock would invert the order. Read without locks: the revision check below refuses any
    // change of the members.
    let snapshot = repo::members_at_revision(tx, unit, input.cluster).await?;
    let read_revision = snapshot.first().map(|&(_, revision)| revision);
    let members: Vec<_> = snapshot.into_iter().map(|(id, _)| id).collect();
    let locked = if members.is_empty() {
        None
    } else {
        let members: Vec<_> = members
            .iter()
            .copied()
            .map(ApplicationId::from_uuid)
            .collect();
        Some(bulk::lock(tx, unit, &members).await?)
    };
    let cluster = repo::lock(tx, unit, input.cluster)
        .await?
        .ok_or(ReviewError::NotFound)?;
    if cluster.status != ClusterStatus::Open.as_str() {
        return Err(ReviewError::Reviewed);
    }
    if cluster.revision != input.revision || read_revision != Some(cluster.revision) {
        return Err(ReviewError::Changed {
            revision: cluster.revision,
        });
    }
    let member_set: BTreeSet<_> = members.iter().copied().collect();
    if ids.iter().any(|id| !member_set.contains(id)) {
        return Err(ReviewError::NotAMember);
    }

    // A colleague's rejection since the page loaded is stale too. Check every selection
    // before excluding members already rejected at the stage and revision the reviewer saw.
    if let Some(locked) = &locked {
        let stale = locked.stale_selections(|id| {
            selected
                .get(&id)
                .map(|item| (item.from_stage, item.expected_revision))
        });
        if !stale.is_empty() {
            // An already rejected member needs no move, so the pipeline cannot check
            // the full selection for us. On refusal, still report all live offers under
            // the same application locks, before any target stage locks or writes.
            let offer_live = crate::offers::holding(tx, unit, &ids).await?;
            return Err(BulkMoveRefusal::Items(bulk::RefusedItems {
                stale,
                offer_live,
                ..Default::default()
            })
            .into());
        }
    }
    // A member already rejected is recorded so, without a move.
    let standing: BTreeSet<_> = repo::standing_rejected(tx, unit, &ids)
        .await?
        .into_iter()
        .collect();
    let moved: Vec<_> = ids
        .iter()
        .copied()
        .filter(|id| !standing.contains(id))
        .collect();
    let mut bulk_move_ids = Vec::new();
    if let Some(locked) = locked.filter(|_| !moved.is_empty()) {
        let targets: BTreeMap<_, _> = repo::rejection_stages(tx, unit, &moved)
            .await?
            .into_iter()
            .collect();
        let items = moved
            .iter()
            .map(|id| {
                let selection = selected[id];
                let to_stage = targets.get(id).ok_or(ApplicationError::ArchivedTarget)?;
                Ok(BulkItem {
                    application: selection.application,
                    from_stage: selection.from_stage,
                    expected_revision: selection.expected_revision,
                    to_stage: PipelineStageId::from_uuid(*to_stage),
                })
            })
            .collect::<Result<_, ApplicationError>>()?;
        let movement = BulkMove {
            items,
            moved_by: CreatedBy::User(input.reviewed_by).into(),
            audit_actor: Actor::User(input.reviewed_by),
            trace_id: input.trace_id.clone(),
            at: input.at,
        };
        bulk_move_ids = bulk::move_locked(tx, locked, movement, queue)
            .await?
            .bulk_move_ids;
    }

    let kept: Vec<_> = members
        .into_iter()
        .filter(|id| !selected.contains_key(id))
        .collect();
    let kept_count = i32::try_from(kept.len()).unwrap_or(i32::MAX);
    repo::record_review(
        tx,
        unit,
        NewReview {
            cluster: input.cluster,
            decision: input.decision,
            revision: input.revision,
            reviewed_by: input.reviewed_by,
            rejected: &ids,
            moved: &moved,
            kept_count,
            bulk_move_ids: &bulk_move_ids,
            at: input.at,
        },
    )
    .await?;
    crate::repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::User(input.reviewed_by),
            subject: Subject::BusinessUnit(unit),
            event: AuditEvent::SpamClusterReviewed {
                cluster_id: input.cluster,
                decision: input.decision,
                rejected_count: i32::try_from(ids.len()).unwrap_or(i32::MAX),
                kept_count,
                bulk_move_ids: bulk_move_ids.clone(),
            },
            trace_id: input.trace_id,
            occurred_at: input.at,
        },
    )
    .await?;
    let cluster = repo::get(tx, unit, input.cluster)
        .await?
        .ok_or(ReviewError::NotFound)?;
    Ok(Reviewed {
        cluster,
        rejected: ids.into_iter().map(ApplicationId::from_uuid).collect(),
        kept: kept.into_iter().map(ApplicationId::from_uuid).collect(),
        bulk_move_ids,
    })
}
