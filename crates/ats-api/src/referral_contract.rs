//! Referral link contracts (career-site-and-fast-apply spec §7.10), published for clients before
//! the handlers ship. No operation here is served.

use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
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

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links", tag = "referrals",
    operation_id = "createReferralLink",
    description = "Referral link contract preview. Requires a user session with referrals.create, and Origin.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The caller already had a link to the job.", body = ReferralLink),
        (status = 201, description = "Created.", body = ReferralLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job-state-conflict: the job is not open.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn create_referral_link() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/referral-links", tag = "referrals",
    operation_id = "listReferralLinks",
    description = "Referral link contract preview. The caller's own links. Requires a user session with referrals.create.",
    params(
        ("business_unit_id" = String, Path, format = "uuid"),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "1 to 100. Default 50."),
    ),
    responses(
        (status = 200, description = "Success.", body = ReferralLinkList),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_referral_links() {}

#[derive(OpenApi)]
#[openapi(
    paths(create_referral_link, list_referral_links),
    tags((name = "referrals", description = "Referral link contract preview.")),
)]
struct ReferralContract;

/// Adds the unserved operations, marked `x-contract-only`.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = ReferralContract::openapi();
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post].into_iter().flatten() {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);
}
