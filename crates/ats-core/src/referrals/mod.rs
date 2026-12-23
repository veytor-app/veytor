//! Referral link storage types (career-site-and-fast-apply spec §§5.8, 7.10). Types only: the
//! operations that use them belong to the job distribution slice.

use jiff::Timestamp;

use crate::ids::{BusinessUnitId, JobId, ReferralLinkId, UserId};

/// A row of `referral_links`: one user's link to one job.
///
/// The code attributes an application to the referrer, so the type has no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ReferralLink {
    pub id: ReferralLinkId,
    pub business_unit_id: BusinessUnitId,
    pub job_id: JobId,
    pub referrer_user_id: UserId,
    /// 22 random base-62 characters.
    pub code: String,
    pub created_at: Timestamp,
}
