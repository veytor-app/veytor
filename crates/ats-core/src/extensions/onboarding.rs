//! The onboarding seam (offers spec §7.9; ADR 0015 A4). The accept of an offer launches it in
//! its own transaction. The Community Edition has no onboarding.

use std::fmt;

use jiff::Timestamp;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobOfferId, OnboardingChecklistId};
use crate::offers::dispatch::LinkDelivery;
use crate::storage::BoxFuture;
use crate::tenancy::TenantTx;

/// What an accepted offer gives its onboarding.
#[derive(Debug, Clone, Copy)]
pub struct LaunchInput {
    pub unit: BusinessUnitId,
    pub offer_id: JobOfferId,
    pub candidate_id: CandidateId,
    /// How the link that signed reached the candidate: the first onboarding link follows it.
    pub link_delivery: LinkDelivery,
    pub now: Timestamp,
}

pub trait Onboarding: fmt::Debug + Send + Sync {
    /// Writes the checklist of an accepted offer, or nothing. An error rolls the accept back.
    fn launch<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        input: LaunchInput,
    ) -> BoxFuture<'a, Result<Option<OnboardingChecklistId>, DbError>>;
}

#[derive(Debug)]
pub struct CommunityOnboarding;

impl Onboarding for CommunityOnboarding {
    fn launch<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _input: LaunchInput,
    ) -> BoxFuture<'a, Result<Option<OnboardingChecklistId>, DbError>> {
        Box::pin(async { Ok(None) })
    }
}
