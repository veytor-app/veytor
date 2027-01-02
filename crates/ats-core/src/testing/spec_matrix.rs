//! The role matrix of spec §6.2, written out again from the spec's text, independently of
//! [`crate::auth::permissions::MATRIX`]. Tests compare the two, so a change to one without the
//! other fails.

use crate::auth::OrgRole;
use crate::auth::permissions::{BusinessUnitRole, OrgPermission, UnitPermission};

use BusinessUnitRole::{ClientReviewer, HiringManager, Interviewer, Recruiter};

/// Whether a user with `org_role` and membership roles `memberships` holds `permission`, as the
/// spec's table reads.
pub fn user_holds(
    org_role: OrgRole,
    memberships: &[BusinessUnitRole],
    permission: OrgPermission,
) -> bool {
    let owner = org_role == OrgRole::Owner;
    let owner_or_admin = matches!(org_role, OrgRole::Owner | OrgRole::Admin);
    // "members who are not only `client_reviewer`".
    let only_client_reviewer =
        !memberships.is_empty() && memberships.iter().all(|role| *role == ClientReviewer);
    match permission {
        OrgPermission::OrganizationRead => true,
        OrgPermission::OrganizationManage => owner_or_admin,
        OrgPermission::OwnersManage => owner,
        OrgPermission::UsersRead => owner_or_admin || !only_client_reviewer,
        OrgPermission::UsersManage => owner_or_admin,
        OrgPermission::BusinessUnitsManage => owner_or_admin,
        OrgPermission::RolesRead => owner_or_admin || !only_client_reviewer,
        OrgPermission::ApiKeysManage => owner_or_admin,
        OrgPermission::LlmCredentialsManage => owner_or_admin,
        // Consent and privacy spec §7.10.
        OrgPermission::PrivacyRead => owner_or_admin,
        OrgPermission::PrivacyManage => owner_or_admin,
        OrgPermission::SsoManage => owner,
        // Async screening spec §7.1.
        OrgPermission::MessagingManage => owner_or_admin,
        // Enterprise license spec §7.1.
        OrgPermission::LicenseRead => owner_or_admin,
        // MCP spec §7.1.
        OrgPermission::McpKeysManageOwn => {
            owner_or_admin
                || memberships
                    .iter()
                    .any(|role| matches!(role, Recruiter | HiringManager))
        }
        // MCP and webhooks spec §7.1.
        OrgPermission::WebhooksManage => owner_or_admin,
    }
}

/// Whether a user with `org_role` holds `permission` in a unit where their membership role is
/// `role` (`None`: no membership there).
pub fn user_holds_in(
    org_role: OrgRole,
    role: Option<BusinessUnitRole>,
    permission: UnitPermission,
) -> bool {
    if matches!(org_role, OrgRole::Owner | OrgRole::Admin) {
        return true;
    }
    let Some(role) = role else {
        return false;
    };
    unit_role_holds(role, permission)
}

/// Whether a business unit role holds `permission` in its unit.
pub fn unit_role_holds(role: BusinessUnitRole, permission: UnitPermission) -> bool {
    let granted: &[BusinessUnitRole] = match permission {
        UnitPermission::BusinessUnitRead => {
            &[Recruiter, HiringManager, Interviewer, ClientReviewer]
        }
        UnitPermission::JobsRead => &[Recruiter, HiringManager, Interviewer, ClientReviewer],
        UnitPermission::JobsManage => &[Recruiter],
        UnitPermission::JobsApprove => &[HiringManager],
        UnitPermission::ApplicationsRead => &[Recruiter, HiringManager, ClientReviewer],
        UnitPermission::ApplicationsManage => &[Recruiter, HiringManager],
        UnitPermission::CandidatesRead => &[Recruiter, HiringManager, ClientReviewer],
        UnitPermission::CandidatesManage => &[Recruiter],
        UnitPermission::CandidatesPiiRead => &[Recruiter, HiringManager],
        UnitPermission::InterviewsFeedbackWrite => &[Recruiter, HiringManager, Interviewer],
        UnitPermission::ScorecardsReadAll => &[Recruiter, HiringManager],
        UnitPermission::ScreeningRead => &[Recruiter, HiringManager],
        UnitPermission::OffersRead => &[Recruiter, HiringManager],
        UnitPermission::OffersManage => &[Recruiter],
        UnitPermission::OffersApprove => &[HiringManager],
        UnitPermission::ScreeningManage => &[],
        UnitPermission::CareerSiteManage | UnitPermission::ImportsManage => &[Recruiter],
        // Assessments spec §7.1.
        UnitPermission::AssessmentsRead => &[Recruiter, HiringManager],
        UnitPermission::AssessmentsManage => &[Recruiter],
        // Interviews spec §7.1.
        UnitPermission::InterviewsRead => &[Recruiter, HiringManager],
        UnitPermission::InterviewsManage => &[Recruiter],
        UnitPermission::AnalyticsRead => &[Recruiter, HiringManager],
        UnitPermission::OutreachManage => &[Recruiter],
        UnitPermission::OutreachRead => &[Recruiter, HiringManager],
        // Analytics and spam spec §7.1.
        UnitPermission::SpamReview => &[Recruiter],
        UnitPermission::ReferralsCreate => &[Recruiter, HiringManager, Interviewer],
        // Interview scheduling spec §7.1.
        UnitPermission::SchedulingRead | UnitPermission::SchedulingManage => {
            &[Recruiter, HiringManager]
        }
    };
    granted.contains(&role)
}

/// Whether an organization-wide `admin` API key holds `permission`: "the admin row minus
/// `api_keys.manage` and `llm_credentials.manage`", and never `privacy.manage` ("users only,
/// never an API key", consent and privacy spec §7.10).
pub fn admin_key_holds(permission: OrgPermission) -> bool {
    user_holds(OrgRole::Admin, &[], permission)
        && !matches!(
            permission,
            OrgPermission::ApiKeysManage
                | OrgPermission::LlmCredentialsManage
                | OrgPermission::PrivacyManage
                | OrgPermission::WebhooksManage
                | OrgPermission::MessagingManage
                // MCP spec §7.1: users only.
                | OrgPermission::McpKeysManageOwn
        )
}

/// Whether a business unit API key holds `permission`: "exactly its role's grants in its unit
/// and `organization.read`".
pub fn unit_key_holds(permission: OrgPermission) -> bool {
    permission == OrgPermission::OrganizationRead
}

/// Whether an API key (of any grant) can ever hold the unit permission: `jobs.approve` is for
/// users only (job requisitions spec §7.2), as are scorecards.read_all (pipeline spec §7.1) and
/// career_site.manage and referrals.create (career site spec §7.1).
pub fn key_may_hold_unit(permission: UnitPermission) -> bool {
    !matches!(
        permission,
        UnitPermission::JobsApprove
            | UnitPermission::ScorecardsReadAll
            | UnitPermission::OffersApprove
            | UnitPermission::InterviewsRead
            | UnitPermission::InterviewsManage
            | UnitPermission::ScreeningManage
            | UnitPermission::CareerSiteManage
            | UnitPermission::ReferralsCreate
            | UnitPermission::ImportsManage
            | UnitPermission::SpamReview
    )
}
