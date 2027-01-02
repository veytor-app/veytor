//! The single visibility decision for interview content and synthesis (ADR 0026 A3).

use super::transcripts::Error;
use crate::ids::{ApplicationId, BusinessUnitId, PipelineStageId, UserId};
use crate::scorecards::{self, Status};
use crate::tenancy::TenantTx;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Access {
    pub unit: BusinessUnitId,
    pub user: UserId,
    pub read: bool,
    pub manage: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Full,
    SynthesisLocked,
    None,
}

pub fn visible_for(access: Access, interviewer: Option<Uuid>, panel: Option<Status>) -> Visibility {
    if interviewer == Some(access.user.as_uuid()) && panel.is_some() {
        return Visibility::Full;
    }
    if !access.read && !access.manage {
        return Visibility::None;
    }
    if panel == Some(Status::Requested) && interviewer != Some(access.user.as_uuid()) {
        Visibility::SynthesisLocked
    } else {
        Visibility::Full
    }
}

pub(super) async fn own_panel(
    tx: &mut TenantTx,
    access: Access,
    application: Uuid,
) -> Result<Vec<(PipelineStageId, Status)>, Error> {
    Ok(scorecards::panel_statuses(
        tx,
        access.unit,
        ApplicationId::from_uuid(application),
        access.user,
    )
    .await?)
}

pub(super) async fn authorize(
    tx: &mut TenantTx,
    access: Access,
    application: Uuid,
    stage: Uuid,
    interviewer: Option<Uuid>,
    write: bool,
) -> Result<Visibility, Error> {
    let panel = own_panel(tx, access, application)
        .await?
        .into_iter()
        .find_map(|(id, status)| (id.as_uuid() == stage).then_some(status));
    let own = interviewer == Some(access.user.as_uuid());
    if write && !access.manage && (!own || panel.is_none()) {
        return Err(Error::Forbidden);
    }
    match visible_for(access, interviewer, panel) {
        Visibility::None if own => Err(Error::Forbidden),
        Visibility::None => Err(Error::NotFound),
        visibility => Ok(visibility),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blind_review_and_panel_removal_apply_even_to_the_original_uploader() {
        let user = UserId::new();
        let panelist = Access {
            unit: BusinessUnitId::new(),
            user,
            read: false,
            manage: false,
        };
        let reader = Access {
            read: true,
            ..panelist
        };
        let own = Some(user.as_uuid());
        let other = Some(UserId::new().as_uuid());
        assert_eq!(
            visible_for(panelist, own, Some(Status::Requested)),
            Visibility::Full
        );
        assert_eq!(visible_for(panelist, own, None), Visibility::None);
        assert_eq!(
            visible_for(panelist, other, Some(Status::Submitted)),
            Visibility::None
        );
        assert_eq!(
            visible_for(reader, other, Some(Status::Requested)),
            Visibility::SynthesisLocked
        );
        assert_eq!(
            visible_for(reader, own, Some(Status::Requested)),
            Visibility::Full
        );
        assert_eq!(
            visible_for(reader, other, Some(Status::Submitted)),
            Visibility::Full
        );
        assert_eq!(visible_for(reader, own, None), Visibility::Full);
    }
}
