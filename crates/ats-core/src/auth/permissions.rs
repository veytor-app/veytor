//! Roles, permissions, and the role matrix (spec §6).
//!
//! [`MATRIX`] is the one source of truth: every permission with the organization roles and the
//! business unit roles that hold it. [`Permissions`] applies it to one principal (a user with
//! their memberships, or an API key with its grant), and `GET /v1/roles` publishes it read-only.
//! A snapshot test (`role_matrix.snapshot`) makes every change to it visible in review.
//!
//! How a row grants a permission:
//!
//! - **Owners and admins** hold an organization permission when their role is in the row, and
//!   every business unit permission in their row in every unit of their organization.
//! - **Members** hold an organization permission when one of their memberships has a business
//!   unit role in the row, or, with no membership at all, when `member` is in the row. So
//!   `users.read` and `roles.read` are held by every member except one whose memberships are all
//!   `client_reviewer`. A member holds a business unit permission only in a unit where their
//!   membership role is in the row.
//! - **API keys** never hold `owners.manage`, `api_keys.manage`, `llm_credentials.manage`,
//!   `privacy.manage`, `sso.manage`, or `mcp_keys.manage_own`, and never `jobs.approve`,
//!   `scorecards.read_all`, `career_site.manage`, or `referrals.create` in any unit. An
//!   organization-wide `admin` key holds the rest of the admin row. A business unit key
//!   holds `organization.read` and its role's available permissions in its unit.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::auth::OrgRole;
use crate::extensions::Edition;
use crate::ids::BusinessUnitId;

/// An organization-wide permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OrgPermission {
    OrganizationRead,
    OrganizationManage,
    OwnersManage,
    UsersRead,
    UsersManage,
    BusinessUnitsManage,
    RolesRead,
    ApiKeysManage,
    LlmCredentialsManage,
    /// The compliance audit trail and the privacy registers (consent and privacy spec §7.10).
    PrivacyRead,
    /// Irreversible privacy operations: erasure, and AI audit chain verification (consent and
    /// privacy spec §7.10). Users only, never an API key.
    PrivacyManage,
    /// Configure an organization's OIDC identity provider (spec §9.2). Owners only.
    SsoManage,
    /// Messaging channel accounts and their provider secrets (async screening spec §7.1). Users
    /// only, never an API key, like `llm_credentials.manage`.
    MessagingManage,
    /// Read the organization's license status (enterprise license spec §7.1).
    LicenseRead,
    /// Create, list, and revoke the caller's own MCP keys (MCP spec §7.1). Users only.
    McpKeysManageOwn,
    /// Manage webhook endpoints and read their deliveries (MCP and webhooks spec §7.1). Users
    /// only, never an API key.
    WebhooksManage,
}

/// A permission checked in one business unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UnitPermission {
    BusinessUnitRead,
    JobsRead,
    JobsManage,
    /// Approves or rejects a job's submission (job requisitions spec §7.2). Users only, never
    /// an API key: a person always opens the gate.
    JobsApprove,
    ApplicationsRead,
    ApplicationsManage,
    OffersRead,
    OffersManage,
    /// Sign off an offer (offers spec §7.1). Never an API key: a person always does.
    OffersApprove,
    CandidatesRead,
    CandidatesManage,
    CandidatesPiiRead,
    InterviewsFeedbackWrite,
    /// Scorecard content is only available to staff and remains subject to blind review.
    ScorecardsReadAll,
    /// Reads screening sessions, messages, transcripts, audio, and scores (async screening spec
    /// §7.1). Never `client_reviewer`: audio and free answers cannot be masked.
    ScreeningRead,
    /// Confirm the recipient of a quarantined screening session (async screening spec §7.1).
    /// Users only, never an API key: it is an attested human act.
    ScreeningManage,
    /// Reads, generates, edits, and publishes the unit's career site. Users only, never an API
    /// key: generation spends the unit's budget and publishing is a person's decision
    /// (career site spec §7.1).
    CareerSiteManage,
    /// Reads the recruiting dashboards of the unit (analytics spec §7.1).
    AnalyticsRead,
    /// Import prospects and manage outreach sequences.
    OutreachManage,
    /// Read the unit's prospects and sequences.
    OutreachRead,
    /// Lists, reads and reviews the unit's suspected spam clusters (analytics and spam spec
    /// §7.1). Users only, never an API key: a person always decides.
    SpamReview,
    /// Create and list the caller's own referral links. Never an API key: a referral link
    /// belongs to a person (career site spec §7.1).
    ReferralsCreate,
    /// Reads the unit's interviewer pools, scheduling links, and interviews (interview
    /// scheduling spec §7.1).
    SchedulingRead,
    /// Manages the unit's interviewer pools and scheduling links, and cancels interviews.
    SchedulingManage,
    /// Upload, map, preview, commit and stop imports (migration importer spec §7.2). Users
    /// only, never an API key or an MCP key.
    ImportsManage,
    /// Reads the unit's assessment templates, answer keys included, submissions, and results
    /// (assessments spec §7.1). Never `interviewer` or `client_reviewer`.
    AssessmentsRead,
    /// Creates, edits, and archives assessment templates; sends, resends, and cancels
    /// assessments.
    AssessmentsManage,
    /// Reads the unit's interviews, transcripts and recordings (interviews spec §7.1). Users
    /// only, never an API key: interview content is for people.
    InterviewsRead,
    /// Uploads, changes and deletes the unit's interviews (interviews spec §7.1). Users only,
    /// never an API key.
    InterviewsManage,
}

impl OrgPermission {
    pub const ALL: [Self; 16] = [
        Self::OrganizationRead,
        Self::OrganizationManage,
        Self::OwnersManage,
        Self::UsersRead,
        Self::UsersManage,
        Self::BusinessUnitsManage,
        Self::RolesRead,
        Self::ApiKeysManage,
        Self::LlmCredentialsManage,
        Self::PrivacyRead,
        Self::PrivacyManage,
        Self::SsoManage,
        Self::MessagingManage,
        Self::LicenseRead,
        Self::McpKeysManageOwn,
        Self::WebhooksManage,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OrganizationRead => "organization.read",
            Self::OrganizationManage => "organization.manage",
            Self::OwnersManage => "owners.manage",
            Self::UsersRead => "users.read",
            Self::UsersManage => "users.manage",
            Self::BusinessUnitsManage => "business_units.manage",
            Self::RolesRead => "roles.read",
            Self::ApiKeysManage => "api_keys.manage",
            Self::LlmCredentialsManage => "llm_credentials.manage",
            Self::PrivacyRead => "privacy.read",
            Self::PrivacyManage => "privacy.manage",
            Self::SsoManage => "sso.manage",
            Self::MessagingManage => "messaging.manage",
            Self::LicenseRead => "license.read",
            Self::McpKeysManageOwn => "mcp_keys.manage_own",
            Self::WebhooksManage => "webhooks.manage",
        }
    }

    /// Whether an API key can ever hold this permission (spec §6.1): a key is never an owner,
    /// never manages keys, LLM credentials, or messaging accounts (they hold provider secrets),
    /// and never holds `privacy.manage` (consent and privacy spec §7.10: erasure cannot be
    /// undone).
    pub fn available_to_api_keys(self) -> bool {
        !matches!(
            self,
            Self::OwnersManage
                | Self::ApiKeysManage
                | Self::LlmCredentialsManage
                | Self::PrivacyManage
                | Self::SsoManage
                | Self::WebhooksManage
                | Self::MessagingManage
                | Self::McpKeysManageOwn
        )
    }
}

impl UnitPermission {
    pub const ALL: [Self; 27] = [
        Self::BusinessUnitRead,
        Self::JobsRead,
        Self::JobsManage,
        Self::JobsApprove,
        Self::ApplicationsRead,
        Self::ApplicationsManage,
        Self::OffersRead,
        Self::OffersManage,
        Self::OffersApprove,
        Self::CandidatesRead,
        Self::CandidatesManage,
        Self::CandidatesPiiRead,
        Self::InterviewsFeedbackWrite,
        Self::ScorecardsReadAll,
        Self::ScreeningRead,
        Self::ScreeningManage,
        Self::CareerSiteManage,
        Self::AnalyticsRead,
        Self::OutreachManage,
        Self::OutreachRead,
        Self::SpamReview,
        Self::ReferralsCreate,
        Self::SchedulingRead,
        Self::SchedulingManage,
        Self::ImportsManage,
        Self::AssessmentsRead,
        Self::AssessmentsManage,
        Self::InterviewsRead,
        Self::InterviewsManage,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::BusinessUnitRead => "business_unit.read",
            Self::JobsRead => "jobs.read",
            Self::JobsManage => "jobs.manage",
            Self::JobsApprove => "jobs.approve",
            Self::ApplicationsRead => "applications.read",
            Self::ApplicationsManage => "applications.manage",
            Self::OffersRead => "offers.read",
            Self::OffersManage => "offers.manage",
            Self::OffersApprove => "offers.approve",
            Self::CandidatesRead => "candidates.read",
            Self::CandidatesManage => "candidates.manage",
            Self::CandidatesPiiRead => "candidates.pii.read",
            Self::InterviewsFeedbackWrite => "interviews.feedback.write",
            Self::ScorecardsReadAll => "scorecards.read_all",
            Self::ScreeningRead => "screening.read",
            Self::ScreeningManage => "screening.manage",
            Self::CareerSiteManage => "career_site.manage",
            Self::AnalyticsRead => "analytics.read",
            Self::OutreachManage => "outreach.manage",
            Self::OutreachRead => "outreach.read",
            Self::SpamReview => "spam.review",
            Self::ReferralsCreate => "referrals.create",
            Self::SchedulingRead => "scheduling.read",
            Self::SchedulingManage => "scheduling.manage",
            Self::ImportsManage => "imports.manage",
            Self::AssessmentsRead => "assessments.read",
            Self::AssessmentsManage => "assessments.manage",
            Self::InterviewsRead => "interviews.read",
            Self::InterviewsManage => "interviews.manage",
        }
    }

    /// Whether an API key can ever hold this permission: `jobs.approve` never goes to a key, so
    /// a person always opens the approval gate (job requisitions spec §7.2). Scorecard
    /// content is also restricted to staff sessions (pipeline spec §7.6), and so is
    /// `career_site.manage` and `referrals.create` (career site spec §7.1).
    pub fn available_to_api_keys(self) -> bool {
        !matches!(
            self,
            Self::JobsApprove
                | Self::ScorecardsReadAll
                | Self::OffersApprove
                | Self::ScreeningManage
                | Self::CareerSiteManage
                | Self::ReferralsCreate
                | Self::ImportsManage
                | Self::InterviewsRead
                | Self::InterviewsManage
                | Self::SpamReview
        )
    }
}

impl OrgRole {
    pub const ALL: [Self; 3] = [Self::Owner, Self::Admin, Self::Member];
}

/// A role in one business unit, held through a membership by a `member` user (spec §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BusinessUnitRole {
    Recruiter,
    HiringManager,
    Interviewer,
    /// Enterprise only, and only in an external-client unit (spec §9.1).
    ClientReviewer,
}

impl BusinessUnitRole {
    pub const ALL: [Self; 4] = [
        Self::Recruiter,
        Self::HiringManager,
        Self::Interviewer,
        Self::ClientReviewer,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recruiter => "recruiter",
            Self::HiringManager => "hiring_manager",
            Self::Interviewer => "interviewer",
            Self::ClientReviewer => "client_reviewer",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.as_str() == value)
    }

    /// The edition that can assign this role. Both editions list every role.
    pub fn edition(self) -> Edition {
        match self {
            Self::ClientReviewer => Edition::Enterprise,
            _ => Edition::Community,
        }
    }

    /// The one rule for granting this role in a unit, by invitation, by assignment, or at the
    /// acceptance of an invitation (spec §9.1): `client_reviewer` only when the organization's
    /// license allows `white_label_rpo` and only in an external-client unit, whose PII the
    /// Enterprise masker hides from it; every other role always, in every unit.
    ///
    /// The license is checked first: without the module (and so always in the Community build)
    /// `client_reviewer` is refused as an Enterprise feature whatever the unit.
    pub fn grantable_in(
        self,
        white_label_rpo: bool,
        external_client_unit: bool,
    ) -> Result<(), NotGrantable> {
        if self.edition() == Edition::Enterprise && !white_label_rpo {
            return Err(NotGrantable::EnterpriseOnly);
        }
        if self == Self::ClientReviewer && !external_client_unit {
            return Err(NotGrantable::NotExternalClient);
        }
        Ok(())
    }
}

/// Why a business unit role is not granted in a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotGrantable {
    /// The role needs an Enterprise module the license does not allow: `403 enterprise-feature`.
    EnterpriseOnly,
    /// `client_reviewer` in a unit that is not an external client: `422 validation-failed`.
    NotExternalClient,
}

/// What an API key may do (spec §5.5): organization-wide `admin`, or one business unit role in
/// one unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApiKeyGrant {
    OrganizationAdmin,
    BusinessUnit {
        business_unit_id: BusinessUnitId,
        role: BusinessUnitRole,
    },
}

/// One permission, organization-wide or per unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    Organization(OrgPermission),
    BusinessUnit(UnitPermission),
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Organization(p) => p.as_str(),
            Self::BusinessUnit(p) => p.as_str(),
        }
    }
}

/// One row of the role matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatrixRow {
    pub permission: Permission,
    /// For an organization permission: the organization roles that hold it (`member` meaning a
    /// member without any membership). For a business unit permission: the organization roles
    /// that hold it in every unit.
    pub organization_roles: &'static [OrgRole],
    /// The business unit roles whose holders get the permission: organization-wide for an
    /// organization permission, in the membership's unit for a business unit permission.
    pub business_unit_roles: &'static [BusinessUnitRole],
}

use BusinessUnitRole::{ClientReviewer, HiringManager, Interviewer, Recruiter};
use OrgRole::{Admin, Member, Owner};

const fn org(
    permission: OrgPermission,
    organization_roles: &'static [OrgRole],
    business_unit_roles: &'static [BusinessUnitRole],
) -> MatrixRow {
    MatrixRow {
        permission: Permission::Organization(permission),
        organization_roles,
        business_unit_roles,
    }
}

const fn unit(
    permission: UnitPermission,
    business_unit_roles: &'static [BusinessUnitRole],
) -> MatrixRow {
    MatrixRow {
        permission: Permission::BusinessUnit(permission),
        organization_roles: &[Owner, Admin],
        business_unit_roles,
    }
}

/// The role matrix of spec §6.2, one row per permission, in the spec's order.
pub const MATRIX: [MatrixRow; 43] = [
    org(
        OrgPermission::OrganizationRead,
        &[Owner, Admin, Member],
        &[Recruiter, HiringManager, Interviewer, ClientReviewer],
    ),
    org(OrgPermission::OrganizationManage, &[Owner, Admin], &[]),
    org(OrgPermission::OwnersManage, &[Owner], &[]),
    org(
        OrgPermission::UsersRead,
        &[Owner, Admin, Member],
        &[Recruiter, HiringManager, Interviewer],
    ),
    org(OrgPermission::UsersManage, &[Owner, Admin], &[]),
    org(OrgPermission::BusinessUnitsManage, &[Owner, Admin], &[]),
    org(
        OrgPermission::RolesRead,
        &[Owner, Admin, Member],
        &[Recruiter, HiringManager, Interviewer],
    ),
    org(OrgPermission::ApiKeysManage, &[Owner, Admin], &[]),
    org(OrgPermission::LlmCredentialsManage, &[Owner, Admin], &[]),
    org(OrgPermission::PrivacyRead, &[Owner, Admin], &[]),
    org(OrgPermission::PrivacyManage, &[Owner, Admin], &[]),
    org(OrgPermission::SsoManage, &[Owner], &[]),
    org(OrgPermission::MessagingManage, &[Owner, Admin], &[]),
    org(OrgPermission::LicenseRead, &[Owner, Admin], &[]),
    // A member without a membership in an active unit never holds it: the routes derive it from
    // the memberships in active units.
    org(
        OrgPermission::McpKeysManageOwn,
        &[Owner, Admin],
        &[Recruiter, HiringManager],
    ),
    org(OrgPermission::WebhooksManage, &[Owner, Admin], &[]),
    unit(
        UnitPermission::BusinessUnitRead,
        &[Recruiter, HiringManager, Interviewer, ClientReviewer],
    ),
    unit(
        UnitPermission::JobsRead,
        &[Recruiter, HiringManager, Interviewer, ClientReviewer],
    ),
    unit(UnitPermission::JobsManage, &[Recruiter]),
    unit(UnitPermission::JobsApprove, &[HiringManager]),
    unit(
        UnitPermission::ApplicationsRead,
        &[Recruiter, HiringManager, ClientReviewer],
    ),
    unit(
        UnitPermission::ApplicationsManage,
        &[Recruiter, HiringManager],
    ),
    unit(UnitPermission::OffersRead, &[Recruiter, HiringManager]),
    unit(UnitPermission::OffersManage, &[Recruiter]),
    unit(UnitPermission::OffersApprove, &[HiringManager]),
    unit(
        UnitPermission::CandidatesRead,
        &[Recruiter, HiringManager, ClientReviewer],
    ),
    unit(UnitPermission::CandidatesManage, &[Recruiter]),
    unit(
        UnitPermission::CandidatesPiiRead,
        &[Recruiter, HiringManager],
    ),
    unit(
        UnitPermission::InterviewsFeedbackWrite,
        &[Recruiter, HiringManager, Interviewer],
    ),
    unit(
        UnitPermission::ScorecardsReadAll,
        &[Recruiter, HiringManager],
    ),
    unit(UnitPermission::ScreeningRead, &[Recruiter, HiringManager]),
    unit(UnitPermission::ScreeningManage, &[]),
    unit(UnitPermission::CareerSiteManage, &[Recruiter]),
    unit(UnitPermission::AnalyticsRead, &[Recruiter, HiringManager]),
    unit(UnitPermission::OutreachManage, &[Recruiter]),
    unit(UnitPermission::OutreachRead, &[Recruiter, HiringManager]),
    unit(UnitPermission::SpamReview, &[Recruiter]),
    unit(
        UnitPermission::ReferralsCreate,
        &[Recruiter, HiringManager, Interviewer],
    ),
    unit(UnitPermission::SchedulingRead, &[Recruiter, HiringManager]),
    unit(
        UnitPermission::SchedulingManage,
        &[Recruiter, HiringManager],
    ),
    unit(UnitPermission::ImportsManage, &[Recruiter]),
    unit(UnitPermission::AssessmentsRead, &[Recruiter, HiringManager]),
    unit(UnitPermission::AssessmentsManage, &[Recruiter]),
    unit(UnitPermission::InterviewsRead, &[Recruiter, HiringManager]),
    unit(UnitPermission::InterviewsManage, &[Recruiter]),
];

fn row(permission: Permission) -> &'static MatrixRow {
    MATRIX
        .iter()
        .find(|row| row.permission == permission)
        .expect("every permission has a matrix row")
}

/// The business units a principal may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusinessUnitFilter {
    /// Every unit of the organization: owners, admins, and organization-wide keys.
    All,
    /// Only these units.
    Only(BTreeSet<BusinessUnitId>),
}

impl BusinessUnitFilter {
    pub fn contains(&self, id: BusinessUnitId) -> bool {
        match self {
            Self::All => true,
            Self::Only(ids) => ids.contains(&id),
        }
    }
}

/// Why a permission check failed (spec §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// No valid credential. `401 unauthenticated`.
    #[error("unauthenticated")]
    Unauthenticated,
    /// The principal lacks the permission in its own organization. `403 forbidden`.
    #[error("forbidden")]
    Forbidden,
    /// The resource is not in the principal's organization. `404 not-found`.
    #[error("not found")]
    NotFound,
}

/// The permissions one principal holds, computed from [`MATRIX`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permissions {
    organization: BTreeSet<OrgPermission>,
    units: UnitGrants,
    /// Units whose only membership is inert under the license.
    inert: BTreeSet<BusinessUnitId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UnitGrants {
    /// The same permissions in every unit of the organization.
    Everywhere(BTreeSet<UnitPermission>),
    /// Permissions in these units only.
    PerUnit(BTreeMap<BusinessUnitId, BTreeSet<UnitPermission>>),
}

fn unit_permissions_where(held: impl Fn(&MatrixRow) -> bool) -> BTreeSet<UnitPermission> {
    MATRIX
        .iter()
        .filter(|row| held(row))
        .filter_map(|row| match row.permission {
            Permission::BusinessUnit(p) => Some(p),
            Permission::Organization(_) => None,
        })
        .collect()
}

fn org_permissions_where(held: impl Fn(&MatrixRow) -> bool) -> BTreeSet<OrgPermission> {
    MATRIX
        .iter()
        .filter(|row| held(row))
        .filter_map(|row| match row.permission {
            Permission::Organization(p) => Some(p),
            Permission::BusinessUnit(_) => None,
        })
        .collect()
}

impl Permissions {
    /// A user with `org_role` and, for a `member`, their memberships. Owners and admins have no
    /// memberships; any passed for them are ignored.
    ///
    /// The memberships are taken as given: no license is consulted, so a stored
    /// `client_reviewer` membership counts here although a request treats it as inert without
    /// `white_label_rpo` ([`Self::for_licensed_user`], ADR 0003 §5, A4). A caller that passes
    /// stored rows must therefore let that membership give nothing: either at least one
    /// permission it requires is one the `client_reviewer` row does not hold, or it is reached
    /// only by a request whose authentication has already refused the unit.
    pub fn for_user(
        org_role: OrgRole,
        memberships: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
    ) -> Self {
        match org_role {
            Owner | Admin => Self {
                organization: org_permissions_where(|row| {
                    row.organization_roles.contains(&org_role)
                }),
                units: UnitGrants::Everywhere(unit_permissions_where(|row| {
                    row.organization_roles.contains(&org_role)
                })),
                inert: BTreeSet::new(),
            },
            Member => {
                let roles: BTreeSet<BusinessUnitRole> = memberships.values().copied().collect();
                let organization = org_permissions_where(|row| {
                    if roles.is_empty() {
                        row.organization_roles.contains(&Member)
                    } else {
                        roles
                            .iter()
                            .any(|role| row.business_unit_roles.contains(role))
                    }
                });
                let units = memberships
                    .iter()
                    .map(|(&id, role)| {
                        (
                            id,
                            unit_permissions_where(|row| row.business_unit_roles.contains(role)),
                        )
                    })
                    .collect();
                Self {
                    organization,
                    units: UnitGrants::PerUnit(units),
                    inert: BTreeSet::new(),
                }
            }
        }
    }

    /// A user with their stored memberships, as the organization's license lets them act (ADR
    /// 0003 §5, A4). Without `white_label_rpo` every `client_reviewer` membership is inert: it is
    /// removed from `memberships`. A member whose memberships were all inert keeps only the
    /// organization permissions of the `client_reviewer` row and no unit: "no memberships" is
    /// not "all memberships inert", so the `member` row never applies to them.
    pub fn for_licensed_user(
        org_role: OrgRole,
        memberships: &mut BTreeMap<BusinessUnitId, BusinessUnitRole>,
        white_label_rpo: bool,
    ) -> Self {
        let stored = memberships.len();
        let mut inert = BTreeSet::new();
        if !white_label_rpo {
            memberships.retain(|&unit, role| {
                let active = *role != ClientReviewer;
                if !active {
                    inert.insert(unit);
                }
                active
            });
        }
        let permissions = if org_role == Member && stored > 0 && memberships.is_empty() {
            Self {
                organization: org_permissions_where(|row| {
                    row.business_unit_roles.contains(&ClientReviewer)
                }),
                units: UnitGrants::PerUnit(BTreeMap::new()),
                inert: BTreeSet::new(),
            }
        } else {
            Self::for_user(org_role, memberships)
        };
        Self {
            inert,
            ..permissions
        }
    }

    /// Whether the membership in `business_unit` is inert: its resources are `404`, as if the
    /// unit were not there (spec enterprise-license §6.5).
    pub fn is_inert_in(&self, business_unit: BusinessUnitId) -> bool {
        self.inert.contains(&business_unit)
    }

    /// No permission at all: the inbound relay key (resume matching spec §7.4).
    pub fn none() -> Self {
        Self {
            organization: BTreeSet::new(),
            units: UnitGrants::PerUnit(BTreeMap::new()),
            inert: BTreeSet::new(),
        }
    }

    /// An API key with `grant`.
    pub fn for_api_key(grant: &ApiKeyGrant) -> Self {
        match *grant {
            ApiKeyGrant::OrganizationAdmin => {
                let admin = Self::for_user(Admin, &BTreeMap::new());
                let units = match admin.units {
                    UnitGrants::Everywhere(held) => UnitGrants::Everywhere(
                        held.into_iter()
                            .filter(|p| p.available_to_api_keys())
                            .collect(),
                    ),
                    per_unit => per_unit,
                };
                Self {
                    organization: admin
                        .organization
                        .into_iter()
                        .filter(|p| p.available_to_api_keys())
                        .collect(),
                    units,
                    inert: BTreeSet::new(),
                }
            }
            ApiKeyGrant::BusinessUnit {
                business_unit_id,
                role,
            } => Self {
                organization: BTreeSet::from([OrgPermission::OrganizationRead]),
                units: UnitGrants::PerUnit(BTreeMap::from([(
                    business_unit_id,
                    unit_permissions_where(|row| row.business_unit_roles.contains(&role))
                        .into_iter()
                        .filter(|p| p.available_to_api_keys())
                        .collect(),
                )])),
                inert: BTreeSet::new(),
            },
        }
    }

    /// Whether the organization permission is held.
    pub fn has(&self, permission: OrgPermission) -> bool {
        self.organization.contains(&permission)
    }

    /// Whether the permission is held in `business_unit`. The caller has already checked that
    /// the unit belongs to the principal's organization.
    pub fn has_in(&self, business_unit: BusinessUnitId, permission: UnitPermission) -> bool {
        self.in_unit(business_unit).contains(&permission)
    }

    /// `Ok`, or [`AuthError::Forbidden`].
    pub fn require(&self, permission: OrgPermission) -> Result<(), AuthError> {
        if self.has(permission) {
            Ok(())
        } else {
            Err(AuthError::Forbidden)
        }
    }

    /// `Ok`, or [`AuthError::Forbidden`]. The unit must already be known to belong to the
    /// principal's organization (a unit of another organization is `404`, decided before this).
    pub fn require_in(
        &self,
        business_unit: BusinessUnitId,
        permission: UnitPermission,
    ) -> Result<(), AuthError> {
        if self.has_in(business_unit, permission) {
            Ok(())
        } else {
            Err(AuthError::Forbidden)
        }
    }

    /// Every organization permission held, in matrix order.
    pub fn organization(&self) -> impl Iterator<Item = OrgPermission> + '_ {
        self.organization.iter().copied()
    }

    /// Every permission held in `business_unit`, in matrix order.
    pub fn in_unit(&self, business_unit: BusinessUnitId) -> BTreeSet<UnitPermission> {
        match &self.units {
            UnitGrants::Everywhere(held) => held.clone(),
            UnitGrants::PerUnit(units) => units.get(&business_unit).cloned().unwrap_or_default(),
        }
    }

    /// The units in which `business_unit.read` is held.
    pub fn visible_business_units(&self) -> BusinessUnitFilter {
        match &self.units {
            UnitGrants::Everywhere(held) if held.contains(&UnitPermission::BusinessUnitRead) => {
                BusinessUnitFilter::All
            }
            UnitGrants::Everywhere(_) => BusinessUnitFilter::Only(BTreeSet::new()),
            UnitGrants::PerUnit(units) => BusinessUnitFilter::Only(
                units
                    .iter()
                    .filter(|(_, held)| held.contains(&UnitPermission::BusinessUnitRead))
                    .map(|(&id, _)| id)
                    .collect(),
            ),
        }
    }
}

/// The API key grants that hold `permission`: `admin` for the organization-wide key, and each
/// business unit role for a key with that role.
pub fn api_key_grants(permission: Permission) -> Vec<&'static str> {
    let row = row(permission);
    let mut grants = Vec::new();
    let admin_holds = row.organization_roles.contains(&Admin)
        && match permission {
            Permission::Organization(p) => p.available_to_api_keys(),
            Permission::BusinessUnit(p) => p.available_to_api_keys(),
        };
    if admin_holds {
        grants.push("admin");
    }
    for role in [Recruiter, HiringManager, Interviewer] {
        let holds = match permission {
            Permission::Organization(p) => p == OrgPermission::OrganizationRead,
            Permission::BusinessUnit(p) => {
                p.available_to_api_keys() && row.business_unit_roles.contains(&role)
            }
        };
        if holds {
            grants.push(role.as_str());
        }
    }
    grants
}

/// The matrix as text, one permission per line. The snapshot test compares it with the
/// committed `role_matrix.snapshot`.
pub fn render_matrix() -> String {
    let mut out = String::from(
        "# The role matrix (spec §6.2). Regenerate with UPDATE_SNAPSHOTS=1 after a reviewed change.\n\
         # permission | scope | organization roles | business unit roles | API key grants\n",
    );
    for row in &MATRIX {
        let scope = match row.permission {
            Permission::Organization(_) => "organization",
            Permission::BusinessUnit(_) => "business_unit",
        };
        let join = |items: Vec<&str>| {
            if items.is_empty() {
                "-".to_owned()
            } else {
                items.join(", ")
            }
        };
        let _ = writeln!(
            out,
            "{} | {} | {} | {} | {}",
            row.permission.as_str(),
            scope,
            join(row.organization_roles.iter().map(|r| r.as_str()).collect()),
            join(row.business_unit_roles.iter().map(|r| r.as_str()).collect()),
            join(api_key_grants(row.permission)),
        );
    }
    out
}

#[cfg(test)]
mod tests;
