//! The bodies of the referral link operations (career-site-and-fast-apply spec §7.10).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::routes::jobs::JobStatusName;

/// The caller's link to one job.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ReferralLink {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    /// The public job page with the link's `ref` code.
    #[schema(format = "uri")]
    pub url: String,
    #[schema(format = DateTime)]
    pub created_at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ReferralLinkJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
    pub status: JobStatusName,
}

/// One of the caller's own links. It never names a candidate or an application.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ReferralLinkItem {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub job: ReferralLinkJob,
    #[schema(format = "uri")]
    pub url: String,
    /// The applications attributed to the link. An unconfirmed submission is not one.
    pub applications: u64,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ReferralLinkList {
    /// Newest first.
    pub items: Vec<ReferralLinkItem>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}
