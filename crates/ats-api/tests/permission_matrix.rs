//! ATS-001 S4 AC 6: for random principals and business units of their own organization, every
//! operation answers `403 forbidden` exactly when the role matrix denies its permission.
//!
//! The expected answer comes from the spec's table as written in
//! `ats_core::testing::spec_matrix`, independently of the matrix the API uses. Every operation of
//! the router's OpenAPI metadata needs an entry in [`requirement`], so every new route is checked.
//! Each generated organization stores an LLM configuration first (ATS-001 S9a), so reading it
//! succeeds whenever the role may.

mod common;

use std::sync::atomic::{AtomicU32, Ordering};

use ats_api::openapi;
use ats_core::auth::permissions::{BusinessUnitRole, OrgPermission, UnitPermission};
use ats_core::testing::spec_matrix;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};

use common::world::{self, TenantSpec};

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

/// What an operation checks.
#[derive(Debug, Clone, Copy)]
enum Requirement {
    /// Public, or every signed-in user: never `403 forbidden`.
    Nothing,
    /// An organization permission.
    Organization(OrgPermission),
    /// An organization permission on an Enterprise-only route: a caller who holds it gets
    /// `403 enterprise-feature` in the Community build, one who does not `403 forbidden`.
    EnterpriseOrganization(OrgPermission),
    /// An organization permission checked before the object is looked up: `403` exactly when
    /// the matrix denies it.
    OrganizationLookup(OrgPermission),
    /// An organization permission on a route that then verifies the current password: a holder
    /// is refused for the password only.
    OrganizationThenPassword(OrgPermission),
    /// A permission in the unit of the path, through `BusinessUnitScope` (an archived unit is
    /// `404` without `business_units.manage`).
    Unit(UnitPermission),
    /// An organization-level read of the units where the caller holds the permission: `403`
    /// exactly when the caller holds it in none.
    AnyUnit(UnitPermission),
    /// Archived or unreadable units are hidden even from stream subscribers.
    LiveBoard,
    /// A permission in the unit of the path whose operation changes a job's status (job
    /// requisitions spec §7.4, §7.5). `403` exactly when the matrix denies it; whatever else a
    /// caller who holds it gets depends on the job's state (`200`, `409`, or `422`), which the
    /// workflow tests cover. Each request gets a fresh draft job.
    UnitTransition(UnitPermission),
    OutreachPii(UnitPermission),
    /// Approving or rejecting an offer: `403 not-an-approver` exactly when the matrix denies
    /// `offers.approve` (offers spec §7.3).
    OfferDecision,
    /// A permission in the unit of the path on an operation that depends on a screening session
    /// (async screening spec §7.5): `403` exactly when the matrix denies it. The outcomes of a
    /// caller who holds it are the session tests'.
    Screening(UnitPermission),
    /// A caller on no panel: read-all users see the template, client reviewers are forbidden,
    /// and other interviewers see no resource.
    ScorecardRead,
    /// The matrix fixture has no requested row for the caller.
    ScorecardSubmit,
    /// An organization permission behind the business unit scope.
    StaffExport,
    /// `privacy.manage` behind the business unit scope, with an unconfirmed body: `422` for a
    /// caller who may erase.
    StaffErasure,
    /// The Community fixture authenticates the caller before rejecting an Enterprise route.
    EnterpriseFeature,
}

/// The permission each documented operation checks, as spec §7.3 to §7.8 (and consent and
/// privacy spec §7.1) list them, and the request to make: on the caller's unit `{u}`, a candidate
/// `{c}` of that unit, a career site revision `{rev}` of it, a member user `{target}`, pending member invitations `{inv}` (resent)
/// and `{revoked}`, and an API key `{key}` of the caller's organization. `{k}` is unique per request.
fn requirement(
    method: &str,
    path: &str,
) -> Option<(Requirement, &'static str, &'static str, Option<Value>)> {
    use Requirement::*;
    Some(match (method, path) {
        ("post", "/v1/business-units/{business_unit_id}/crm/import-profile") => (
            UnitTransition(UnitPermission::OutreachManage),
            "POST",
            "/v1/business-units/{u}/crm/import-profile",
            Some(
                json!({"job_id":"{pj}","full_name":"Matrix Prospect","email":"matrix-prospect@example.test"}),
            ),
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects") => (
            UnitTransition(UnitPermission::OutreachManage),
            "POST",
            "/v1/business-units/{u}/jobs/{j}/prospects",
            Some(json!({"candidate_id":"{c}"})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects") => (
            UnitTransition(UnitPermission::OutreachRead),
            "GET",
            "/v1/business-units/{u}/jobs/{j}/prospects",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/prospects/{prospect_id}/dismiss") => (
            UnitTransition(UnitPermission::OutreachManage),
            "POST",
            "/v1/business-units/{u}/prospects/{c}/dismiss",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile",
        ) => (
            OutreachPii(UnitPermission::CandidatesRead),
            "GET",
            "/v1/business-units/{u}/candidates/{c}/sourcing-profile",
            None,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile",
        ) => (
            UnitTransition(UnitPermission::OutreachManage),
            "PUT",
            "/v1/business-units/{u}/candidates/{c}/sourcing-profile",
            Some(json!({"headline":"Engineer"})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences") => (
            UnitTransition(UnitPermission::OutreachRead),
            "GET",
            "/v1/business-units/{u}/jobs/{j}/outreach-sequences",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences") => (
            UnitTransition(UnitPermission::OutreachManage),
            "POST",
            "/v1/business-units/{u}/jobs/{j}/outreach-sequences",
            Some(
                json!({"name":"Hello","locale":"en-US","steps":[{"channel":"email","wait_days":0,"subject":"Hello","body":"Hello"}]}),
            ),
        ),
        ("get", "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}") => (
            UnitTransition(UnitPermission::OutreachRead),
            "GET",
            "/v1/business-units/{u}/outreach-sequences/{c}",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}") => (
            UnitTransition(UnitPermission::OutreachManage),
            "PATCH",
            "/v1/business-units/{u}/outreach-sequences/{c}",
            Some(json!({"name":"Updated"})),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/activate",
        ) => (
            UnitTransition(UnitPermission::OutreachManage),
            "POST",
            "/v1/business-units/{u}/outreach-sequences/{c}/activate",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/archive",
        ) => (
            UnitTransition(UnitPermission::OutreachManage),
            "POST",
            "/v1/business-units/{u}/outreach-sequences/{c}/archive",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/preview",
        ) => (
            OutreachPii(UnitPermission::OutreachRead),
            "POST",
            "/v1/business-units/{u}/outreach-sequences/{c}/preview",
            Some(json!({"prospect_id":"{c}"})),
        ),
        ("get", "/healthz") => (Nothing, "GET", "/healthz", None),
        // Messaging webhooks: public, authenticated by the account's secrets.
        ("get", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}") => (
            Nothing,
            "GET",
            "/v1/webhooks/messaging/whatsapp_cloud/00000000-0000-0000-0000-000000000000",
            None,
        ),
        ("post", "/v1/webhooks/email/inbound/{adapter}") => (
            Nothing,
            "POST",
            "/v1/webhooks/email/inbound/generic_json",
            Some(json!({})),
        ),
        ("post", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}") => (
            Nothing,
            "POST",
            "/v1/webhooks/messaging/whatsapp_cloud/00000000-0000-0000-0000-000000000000",
            Some(json!({})),
        ),
        ("get", "/readyz") => (Nothing, "GET", "/readyz", None),
        ("get", "/openapi.json") => (Nothing, "GET", "/openapi.json", None),
        ("get", "/v1/countries") => (Nothing, "GET", "/v1/countries", None),
        ("get", "/v1/edition") => (Nothing, "GET", "/v1/edition", None),
        ("get", "/v1/auth/sso/callback") => {
            (EnterpriseFeature, "GET", "/v1/auth/sso/callback", None)
        }
        ("get", "/v1/sso/oidc") => (EnterpriseFeature, "GET", "/v1/sso/oidc", None),
        ("post", "/v1/auth/sso/start") => (
            EnterpriseFeature,
            "POST",
            "/v1/auth/sso/start",
            Some(json!({ "organization_slug": "nobody", "email": "x@example.com" })),
        ),
        ("put", "/v1/sso/oidc") => (
            EnterpriseFeature,
            "PUT",
            "/v1/sso/oidc",
            Some(json!({
                "issuer": "https://identity.example.com/",
                "client_id": "test-client",
                "client_secret": "test-secret",
                "allowed_email_domains": ["example.com"],
                "enabled": true,
            })),
        ),
        ("delete", "/v1/sso/oidc") => (EnterpriseFeature, "DELETE", "/v1/sso/oidc", None),
        ("get", "/v1/countries/{country_code}/privacy-profile") => {
            (Nothing, "GET", "/v1/countries/BR/privacy-profile", None)
        }
        ("get", "/v1/countries/{country_code}/job-profile") => {
            (Nothing, "GET", "/v1/countries/BR/job-profile", None)
        }
        ("get", "/v1/export-files/interview-recording/{token}") => (
            Nothing,
            "GET",
            "/v1/export-files/interview-recording/unknown-token",
            None,
        ),
        ("get", "/v1/files/{token}") => (Nothing, "GET", "/v1/files/unknown-token", None),
        ("post", "/v1/auth/sessions") => (
            Nothing,
            "POST",
            "/v1/auth/sessions",
            Some(
                json!({ "organization_slug": "nobody", "email": "x@example.com", "password": "wrong password" }),
            ),
        ),
        ("delete", "/v1/auth/sessions/current") => {
            (Nothing, "DELETE", "/v1/auth/sessions/current", None)
        }
        ("get", "/v1/me") => (Nothing, "GET", "/v1/me", None),
        ("get", "/v1/organization") => (
            Organization(OrgPermission::OrganizationRead),
            "GET",
            "/v1/organization",
            None,
        ),
        ("patch", "/v1/organization") => (
            Organization(OrgPermission::OrganizationManage),
            "PATCH",
            "/v1/organization",
            Some(json!({ "name": "Renamed" })),
        ),
        ("get", "/v1/license") => (
            Organization(OrgPermission::LicenseRead),
            "GET",
            "/v1/license",
            None,
        ),
        ("get", "/v1/roles") => (
            Organization(OrgPermission::RolesRead),
            "GET",
            "/v1/roles",
            None,
        ),
        ("get", "/v1/business-units") => (
            Organization(OrgPermission::BusinessUnitsManage),
            "GET",
            "/v1/business-units?include_archived=true",
            None,
        ),
        ("post", "/v1/business-units") => (
            Organization(OrgPermission::BusinessUnitsManage),
            "POST",
            "/v1/business-units",
            Some(json!({ "name": "{n}", "country_code": "US" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/rediscovery") => (
            Unit(UnitPermission::CandidatesPiiRead),
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/rediscovery",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add-plan",
        ) => (
            Unit(UnitPermission::ApplicationsManage),
            "GET",
            "/v1/business-units/{u}/rediscovery-suggestions/00000000-0000-0000-0000-000000000000/add-plan",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add",
        ) => (
            Unit(UnitPermission::ApplicationsManage),
            "POST",
            "/v1/business-units/{u}/rediscovery-suggestions/00000000-0000-0000-0000-000000000000/add",
            Some(json!({ "plan_token": "none" })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/dismiss",
        ) => (
            Unit(UnitPermission::ApplicationsManage),
            "POST",
            "/v1/business-units/{u}/rediscovery-suggestions/00000000-0000-0000-0000-000000000000/dismiss",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/lookup") => (
            Unit(UnitPermission::CandidatesPiiRead),
            "POST",
            "/v1/business-units/{u}/talent-pool/lookup",
            Some(json!({ "key": "nobody@example.test" })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/search") => (
            Unit(UnitPermission::CandidatesPiiRead),
            "POST",
            "/v1/business-units/{u}/talent-pool/search",
            Some(json!({ "semantic_text": "engineer", "filter": {} })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/natural-search") => (
            Unit(UnitPermission::CandidatesPiiRead),
            "POST",
            "/v1/business-units/{u}/talent-pool/natural-search",
            Some(json!({ "query": "engineer" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}") => (
            Unit(UnitPermission::BusinessUnitRead),
            "GET",
            "/v1/business-units/{u}",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}") => (
            Organization(OrgPermission::BusinessUnitsManage),
            "PATCH",
            "/v1/business-units/{u}",
            Some(json!({})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/archive") => (
            Organization(OrgPermission::BusinessUnitsManage),
            "POST",
            "/v1/business-units/{u}/archive",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/unarchive") => (
            Organization(OrgPermission::BusinessUnitsManage),
            "POST",
            "/v1/business-units/{u}/unarchive",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/members") => (
            Unit(UnitPermission::BusinessUnitRead),
            "GET",
            "/v1/business-units/{u}/members",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates") => (
            Unit(UnitPermission::CandidatesRead),
            "GET",
            "/v1/business-units/{u}/candidates",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/candidates") => (
            Unit(UnitPermission::CandidatesManage),
            "POST",
            "/v1/business-units/{u}/candidates",
            Some(json!({ "full_name": "Candidate {k}", "email": "{k}@example.com" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}") => (
            Unit(UnitPermission::CandidatesRead),
            "GET",
            "/v1/business-units/{u}/candidates/{c}",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}") => (
            Unit(UnitPermission::CandidatesManage),
            "PATCH",
            "/v1/business-units/{u}/candidates/{c}",
            Some(json!({ "full_name": "Renamed {k}" })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
        ) => (
            Unit(UnitPermission::CandidatesManage),
            "POST",
            "/v1/business-units/{u}/candidates/{c}/privacy-notice",
            Some(json!({ "received_via": "letter", "given_on": "2026-11-30" })),
        ),
        // Job requisitions spec §7.1, on a draft job `{j}` of the caller's unit.
        ("get", "/v1/business-units/{business_unit_id}/jobs") => (
            Unit(UnitPermission::JobsRead),
            "GET",
            "/v1/business-units/{u}/jobs",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs") => (
            Unit(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs",
            Some(json!({ "title": "Job {k}" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}") => (
            Unit(UnitPermission::JobsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{j}",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}") => (
            Unit(UnitPermission::JobsManage),
            "PATCH",
            "/v1/business-units/{u}/jobs/{j}",
            Some(json!({ "title": "Renamed {k}" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/assessment-templates") => (
            Unit(UnitPermission::AssessmentsRead),
            "GET",
            "/v1/business-units/{u}/assessment-templates",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
        ) => (
            Unit(UnitPermission::AssessmentsRead),
            "GET",
            "/v1/business-units/{u}/applications/00000000-0000-0000-0000-000000000000/assessments",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
        ) => (
            Unit(UnitPermission::AssessmentsManage),
            "POST",
            "/v1/business-units/{u}/applications/00000000-0000-0000-0000-000000000000/assessments",
            Some(json!({"template_id":"00000000-0000-0000-0000-000000000000"})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/assessment-templates") => (
            Unit(UnitPermission::AssessmentsManage),
            "POST",
            "/v1/business-units/{u}/assessment-templates",
            Some(
                json!({"kind":"questionnaire","title":"Screening","questions":[{"type":"single_choice","prompt":"Which HTTP method is idempotent?","points":1,"options":[{"label":"PUT","correct":true},{"label":"POST"}]}]}),
            ),
        ),
        ("get", "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}") => (
            Unit(UnitPermission::AssessmentsRead),
            "GET",
            "/v1/business-units/{u}/assessment-templates/00000000-0000-0000-0000-000000000000",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}") => (
            Unit(UnitPermission::AssessmentsManage),
            "PATCH",
            "/v1/business-units/{u}/assessment-templates/00000000-0000-0000-0000-000000000000",
            Some(json!({"title":"Renamed"})),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive",
        ) => (
            Unit(UnitPermission::AssessmentsManage),
            "POST",
            "/v1/business-units/{u}/assessment-templates/00000000-0000-0000-0000-000000000000/archive",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/assessment-instruments/talvoro-disc-v1") => {
            (
                Unit(UnitPermission::AssessmentsRead),
                "GET",
                "/v1/business-units/{u}/assessment-instruments/talvoro-disc-v1",
                None,
            )
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile") => (
            Unit(UnitPermission::JobsManage),
            "PUT",
            "/v1/business-units/{u}/jobs/{j}/ideal-disc-profile",
            Some(json!({"d":3,"i":1,"s":1,"c":1})),
        ),
        ("delete", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile") => (
            Unit(UnitPermission::JobsManage),
            "DELETE",
            "/v1/business-units/{u}/jobs/{j}/ideal-disc-profile",
            None,
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings") => (
            Unit(UnitPermission::JobsManage),
            "PUT",
            "/v1/business-units/{u}/jobs/{j}/openings",
            Some(json!([{ "target_start_date": "2027-03-01" }, {}])),
        ),
        // The matrix job is a draft, which only `updateJob` changes.
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through") => (
            UnitTransition(UnitPermission::JobsManage),
            "PUT",
            "/v1/business-units/{u}/jobs/{j}/valid-through",
            Some(json!({ "valid_through": "2027-03-01T00:00:00Z" })),
        ),
        // Job requisitions spec §7.7, on the same draft job.
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect") => (
            Unit(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{j}/architect",
            Some(json!({ "brief": "Draft this role {k}" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/applications/{application_id}/offers") => (
            Unit(UnitPermission::OffersRead),
            "GET",
            "/v1/business-units/{u}/applications/{pa}/offers",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/applications/{application_id}/offers") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/applications/{pa}/offers",
            Some(json!({ "job_opening_id": "00000000-0000-4000-8000-000000000000" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/offers") => (
            Unit(UnitPermission::OffersRead),
            "GET",
            "/v1/business-units/{u}/offers",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/offers/{offer_id}") => (
            UnitTransition(UnitPermission::OffersRead),
            "GET",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/offers/{offer_id}") => (
            UnitTransition(UnitPermission::OffersManage),
            "PATCH",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000",
            Some(json!({})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/submit",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/recall") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/recall",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/reopen") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/reopen",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/withdraw") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/withdraw",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve") => (
            OfferDecision,
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/approve",
            Some(json!({ "revision": 1, "recipient_tag": "none" })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/reject") => (
            OfferDecision,
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/reject",
            Some(json!({ "revision": 1, "comment": "Not now." })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/send") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/send",
            Some(json!({})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/resend",
            Some(json!({})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/share") => (
            UnitTransition(UnitPermission::OffersManage),
            "POST",
            "/v1/business-units/{u}/offers/00000000-0000-4000-8000-000000000000/share",
            Some(json!({})),
        ),
        ("get", "/v1/offers/current") => (Nothing, "GET", "/v1/offers/current", None),
        ("get", "/v1/scheduling/current") => (Nothing, "GET", "/v1/scheduling/current", None),
        // A staff session is not a link token: `401` for every role.
        ("get", "/v1/scheduling/current/slots") => (
            Nothing,
            "GET",
            "/v1/scheduling/current/slots?from=2026-03-02T00:00:00Z&to=2026-03-03T00:00:00Z",
            None,
        ),
        ("get", "/v1/scheduling/current/calendar.ics") => {
            (Nothing, "GET", "/v1/scheduling/current/calendar.ics", None)
        }
        ("post", "/v1/scheduling/current/book") => (
            Nothing,
            "POST",
            "/v1/scheduling/current/book",
            Some(
                json!({ "starts_at": "2026-03-02T10:00:00Z", "time_zone": "Etc/UTC",
                "reminder_channel": "email" }),
            ),
        ),
        ("post", "/v1/scheduling/current/reschedule") => (
            Nothing,
            "POST",
            "/v1/scheduling/current/reschedule",
            Some(json!({ "booking_id": "00000000-0000-4000-8000-000000000000" })),
        ),
        ("post", "/v1/scheduling/current/cancel") => (
            Nothing,
            "POST",
            "/v1/scheduling/current/cancel",
            Some(json!({ "booking_id": "00000000-0000-4000-8000-000000000000" })),
        ),
        ("get", "/v1/me/interviews") => (Nothing, "GET", "/v1/me/interviews", None),
        ("post", "/v1/business-units/{business_unit_id}/interviews/{event_id}/cancel") => (
            Unit(UnitPermission::SchedulingManage),
            "POST",
            "/v1/business-units/{u}/interviews/00000000-0000-4000-8000-000000000000/cancel",
            Some(json!({ "reopen_link": false })),
        ),
        ("get", "/v1/screening/current") => (Nothing, "GET", "/v1/screening/current", None),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/void",
        ) => (
            Unit(UnitPermission::AssessmentsManage),
            "POST",
            "/v1/business-units/{u}/assessment-submissions/00000000-0000-0000-0000-000000000000/void",
            Some(json!({"reason":"other"})),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/cancel",
        ) => (
            Unit(UnitPermission::AssessmentsManage),
            "POST",
            "/v1/business-units/{u}/assessment-submissions/00000000-0000-0000-0000-000000000000/cancel",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/share",
        ) => (
            Unit(UnitPermission::AssessmentsManage),
            "POST",
            "/v1/business-units/{u}/assessment-submissions/00000000-0000-0000-0000-000000000000/share",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/resend",
        ) => (
            Unit(UnitPermission::AssessmentsManage),
            "POST",
            "/v1/business-units/{u}/assessment-submissions/00000000-0000-0000-0000-000000000000/resend",
            Some(json!({})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}") => {
            (
                Unit(UnitPermission::AssessmentsRead),
                "GET",
                "/v1/business-units/{u}/assessment-submissions/00000000-0000-0000-0000-000000000000",
                None,
            )
        }
        ("post", "/v1/assessments/current/submit") => (
            Nothing,
            "POST",
            "/v1/assessments/current/submit",
            Some(json!({})),
        ),
        ("put", "/v1/assessments/current/answers/{item_id}") => (
            Nothing,
            "PUT",
            "/v1/assessments/current/answers/b01",
            Some(json!({})),
        ),
        ("post", "/v1/assessments/current/start") => (
            Nothing,
            "POST",
            "/v1/assessments/current/start",
            Some(json!({})),
        ),
        ("get", "/v1/assessments/current") => (Nothing, "GET", "/v1/assessments/current", None),
        ("get", "/v1/assessments/current/submit-status") => (
            Nothing,
            "GET",
            "/v1/assessments/current/submit-status",
            None,
        ),
        ("post", "/v1/offers/current/accept") => (
            Nothing,
            "POST",
            "/v1/offers/current/accept",
            Some(json!({
                "signature_name": "Nobody", "letter_sha256": "x", "disclosure_version": 1,
                "disclosure_sha256": "x", "agree_to_electronic_signature": true,
            })),
        ),
        ("post", "/v1/offers/current/decline") => (
            Nothing,
            "POST",
            "/v1/offers/current/decline",
            Some(json!({ "reason": "other" })),
        ),
        ("get", "/v1/me/offer-approvals") => (Nothing, "GET", "/v1/me/offer-approvals", None),
        // Career site spec §7.3 to §7.5: users with `career_site.manage` only.
        ("get", "/v1/career-site/inspirations") => (
            AnyUnit(UnitPermission::CareerSiteManage),
            "GET",
            "/v1/career-site/inspirations?vertical=other",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/career-site") => (
            Unit(UnitPermission::CareerSiteManage),
            "GET",
            "/v1/business-units/{u}/career-site",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/career-site") => (
            Unit(UnitPermission::CareerSiteManage),
            "PATCH",
            "/v1/business-units/{u}/career-site",
            Some(json!({ "career_site_slug": "{slug}" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/career-site/revisions") => (
            Unit(UnitPermission::CareerSiteManage),
            "GET",
            "/v1/business-units/{u}/career-site/revisions",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/career-site/revisions") => (
            Unit(UnitPermission::CareerSiteManage),
            "POST",
            "/v1/business-units/{u}/career-site/revisions",
            Some(
                json!({ "language": "en-US", "document": { "version": 1, "theme": { "theme_mode": "light", "brand_primary_color": "#1F6FEB", "font_pair": "veytor", "logo_url": null }, "blocks": [ { "type": "hero", "headline": "Join {k}", "subheadline": "", "cta_label": "Roles" }, { "type": "open_roles_board", "title": "Roles", "filters": { "country": true, "department": true } } ] } }),
            ),
        ),
        ("post", "/v1/business-units/{business_unit_id}/career-site/revisions/generate") => (
            Unit(UnitPermission::CareerSiteManage),
            "POST",
            "/v1/business-units/{u}/career-site/revisions/generate",
            Some(json!({ "language": "en-US", "prompt": "Write our site {k}" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}") => (
            Unit(UnitPermission::CareerSiteManage),
            "GET",
            "/v1/business-units/{u}/career-site/revisions/{rev}",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish",
        ) => (
            Unit(UnitPermission::CareerSiteManage),
            "POST",
            "/v1/business-units/{u}/career-site/revisions/{rev}/publish",
            Some(json!({ "expected_published_revision_id": "{published}" })),
        ),
        ("get", "/v1/public/organizations/{organization_slug}/career-sites") => (
            Nothing,
            "GET",
            "/v1/public/organizations/nobody/career-sites",
            None,
        ),
        ("get", "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}") => {
            (
                Nothing,
                "GET",
                "/v1/public/organizations/nobody/career-sites/careers",
                None,
            )
        }
        // Job requisitions spec §7.4 and §7.5, on a fresh draft job `{jx}` with its opening `{ox}`.
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit") => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/submit",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw") => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/withdraw",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve") => (
            UnitTransition(UnitPermission::JobsApprove),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/approve",
            Some(json!({ "approval_id": "00000000-0000-4000-8000-000000000000" })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject") => (
            UnitTransition(UnitPermission::JobsApprove),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/reject",
            Some(json!({
                "approval_id": "00000000-0000-4000-8000-000000000000",
                "comment": "Not now."
            })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish") => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/unpublish",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/close") => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/close",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/approvals") => (
            Unit(UnitPermission::JobsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{j}/approvals",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill",
        ) => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/openings/{ox}/fill",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel",
        ) => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/openings/{ox}/cancel",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen",
        ) => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{jx}/openings/{ox}/reopen",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages") => (
            Unit(UnitPermission::JobsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/stages",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages") => (
            Unit(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{pj}/stages",
            Some(json!({"name":"Phone review"})),
        ),
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}") => (
            Unit(UnitPermission::JobsManage),
            "PATCH",
            "/v1/business-units/{u}/jobs/{pj}/stages/{ps}",
            Some(json!({"name":"Review"})),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive",
        ) => (
            UnitTransition(UnitPermission::JobsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{pj}/stages/{pterminal}/archive",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
        ) => (
            Unit(UnitPermission::JobsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/stages/{pt}/scorecard-template",
            None,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
        ) => (
            Unit(UnitPermission::JobsManage),
            "PUT",
            "/v1/business-units/{u}/jobs/{pj}/stages/{pt}/scorecard-template",
            Some(json!({"attributes":[{"name":"Communication"}]})),
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
        ) => (
            Unit(UnitPermission::ApplicationsManage),
            "PUT",
            "/v1/business-units/{u}/applications/{pa}/stages/{pt}/panel",
            Some(json!({"user_ids":[]})),
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/scorecards",
        ) => (
            ScorecardRead,
            "GET",
            "/v1/business-units/{u}/applications/{pa}/scorecards",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
        ) => (
            ScorecardSubmit,
            "POST",
            "/v1/business-units/{u}/applications/{pa}/stages/{pt}/scorecard",
            Some(json!({"ratings":[],"recommendation":"yes"})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/scorecard-requests") => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "GET",
            "/v1/business-units/{u}/scorecard-requests",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline") => (
            Unit(UnitPermission::ApplicationsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/pipeline",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline/events") => (
            LiveBoard,
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/pipeline/events",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => (
            Unit(UnitPermission::ApplicationsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/applications?stage_id={pt}",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => (
            UnitTransition(UnitPermission::ApplicationsManage),
            "POST",
            "/v1/business-units/{u}/jobs/{pj}/applications",
            Some(json!({"candidate_id":"{c}"})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/applications/{application_id}") => (
            Unit(UnitPermission::ApplicationsRead),
            "GET",
            "/v1/business-units/{u}/applications/{pa}",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/applications") => {
            (
                Unit(UnitPermission::ApplicationsRead),
                "GET",
                "/v1/business-units/{u}/candidates/{c}/applications",
                None,
            )
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
        ) => (
            UnitTransition(UnitPermission::ApplicationsManage),
            "POST",
            "/v1/business-units/{u}/applications/{pa}/move-stage",
            Some(json!({"from_stage_id":"{ps}","to_stage_id":"{pt}","expected_revision":0})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage") => {
            (
                UnitTransition(UnitPermission::ApplicationsManage),
                "POST",
                "/v1/business-units/{u}/jobs/{pj}/applications/move-stage",
                Some(
                    json!({"to_stage_id":"{pt}","items":[{"application_id":"{pa}","from_stage_id":"{ps}","expected_revision":0}]}),
                ),
            )
        }
        ("get", "/v1/business-units/{business_unit_id}/applications/{application_id}/fit") => (
            Unit(UnitPermission::ApplicationsRead),
            "GET",
            "/v1/business-units/{u}/applications/{pa}/fit",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate",
        ) => (
            UnitTransition(UnitPermission::ApplicationsManage),
            "POST",
            "/v1/business-units/{u}/applications/{pa}/fit/evaluate",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/spam-clusters") => (
            Unit(UnitPermission::SpamReview),
            "GET",
            "/v1/business-units/{u}/spam-clusters",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}") => (
            Unit(UnitPermission::SpamReview),
            "GET",
            "/v1/business-units/{u}/spam-clusters/00000000-0000-0000-0000-000000000000",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}/review") => (
            Unit(UnitPermission::SpamReview),
            "POST",
            "/v1/business-units/{u}/spam-clusters/00000000-0000-0000-0000-000000000000/review",
            Some(json!({"decision":"dismiss","revision":1,"reject":[]})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/spam-summary") => (
            Unit(UnitPermission::ApplicationsManage),
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/spam-summary",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links") => (
            Unit(UnitPermission::ReferralsCreate),
            "POST",
            "/v1/business-units/{u}/jobs/{pj}/referral-links",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/referral-links") => (
            Unit(UnitPermission::ReferralsCreate),
            "GET",
            "/v1/business-units/{u}/referral-links",
            None,
        ),
        ("get", "/v1/public/organizations/{organization_slug}/feeds/jobs.xml") => (
            Nothing,
            "GET",
            "/v1/public/organizations/nobody/feeds/jobs.xml",
            None,
        ),
        // Job requisitions spec §7.6: public, no credential.
        ("get", "/v1/public/organizations/{organization_slug}/jobs") => {
            (Nothing, "GET", "/v1/public/organizations/nobody/jobs", None)
        }
        ("get", "/v1/public/organizations/{organization_slug}/jobs/{job_id}") => (
            Nothing,
            "GET",
            "/v1/public/organizations/nobody/jobs/{j}",
            None,
        ),
        ("get", "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form") => (
            Nothing,
            "GET",
            "/v1/public/organizations/nobody/jobs/{j}/application-form",
            None,
        ),
        // Every signed-in user changes their own password; a wrong current one is `401`.
        ("post", "/v1/me/password") => (
            Nothing,
            "POST",
            "/v1/me/password",
            Some(
                json!({ "current_password": "wrong password", "new_password": "a long new password" }),
            ),
        ),
        ("post", "/v1/auth/password-reset") => (
            Nothing,
            "POST",
            "/v1/auth/password-reset",
            Some(json!({ "organization_slug": "nobody", "email": "x@example.com" })),
        ),
        ("post", "/v1/auth/password-reset/confirm") => (
            Nothing,
            "POST",
            "/v1/auth/password-reset/confirm",
            Some(json!({ "token": "unknown", "new_password": "a long new password" })),
        ),
        ("post", "/v1/invitations/lookup") => (
            Nothing,
            "POST",
            "/v1/invitations/lookup",
            Some(json!({ "token": "unknown" })),
        ),
        ("post", "/v1/invitations/accept") => (
            Nothing,
            "POST",
            "/v1/invitations/accept",
            Some(
                json!({ "token": "unknown", "display_name": "X", "password": "a long new password" }),
            ),
        ),
        ("get", "/v1/invitations") => (
            Organization(OrgPermission::UsersManage),
            "GET",
            "/v1/invitations",
            None,
        ),
        ("post", "/v1/invitations") => (
            Organization(OrgPermission::UsersManage),
            "POST",
            "/v1/invitations",
            Some(json!({ "email": "{k}@example.com", "org_role": "member" })),
        ),
        ("post", "/v1/invitations/{invitation_id}/resend") => (
            Organization(OrgPermission::UsersManage),
            "POST",
            "/v1/invitations/{inv}/resend",
            None,
        ),
        ("delete", "/v1/invitations/{invitation_id}") => (
            Organization(OrgPermission::UsersManage),
            "DELETE",
            "/v1/invitations/{revoked}",
            None,
        ),
        ("get", "/v1/users") => (
            Organization(OrgPermission::UsersRead),
            "GET",
            "/v1/users",
            None,
        ),
        ("patch", "/v1/users/{user_id}") => (
            Organization(OrgPermission::UsersManage),
            "PATCH",
            "/v1/users/{target}",
            Some(json!({ "display_name": "Renamed" })),
        ),
        ("put", "/v1/users/{user_id}/memberships") => (
            Organization(OrgPermission::UsersManage),
            "PUT",
            "/v1/users/{target}/memberships",
            Some(json!([])),
        ),
        ("post", "/v1/users/{user_id}/deactivate") => (
            Organization(OrgPermission::UsersManage),
            "POST",
            "/v1/users/{target}/deactivate",
            None,
        ),
        ("post", "/v1/users/{user_id}/reactivate") => (
            Organization(OrgPermission::UsersManage),
            "POST",
            "/v1/users/{target}/reactivate",
            None,
        ),
        // The privacy portal (consent and privacy spec §7.3, §7.4): public, or for a portal
        // session only. A staff session is never `403` there: it is not a portal session (`401`).
        ("post", "/v1/portal/links") => (
            Nothing,
            "POST",
            "/v1/portal/links",
            Some(json!({ "organization_slug": "nobody", "email": "x@example.com" })),
        ),
        ("post", "/v1/portal/sessions") => (
            Nothing,
            "POST",
            "/v1/portal/sessions",
            Some(json!({ "token": "unknown" })),
        ),
        // Fast Apply confirmation (career-site spec §7.6): public, or for an applicant session
        // only.
        ("post", "/v1/portal/application-confirmations") => (
            Nothing,
            "POST",
            "/v1/portal/application-confirmations",
            Some(json!({ "token": "unknown" })),
        ),
        ("get", "/v1/portal/application-submissions") => {
            (Nothing, "GET", "/v1/portal/application-submissions", None)
        }
        ("post", "/v1/portal/application-submissions/{submission_id}/confirmation") => (
            Nothing,
            "POST",
            "/v1/portal/application-submissions/00000000-0000-4000-8000-000000000000/confirmation",
            None,
        ),
        ("delete", "/v1/portal/sessions/current") => {
            (Nothing, "DELETE", "/v1/portal/sessions/current", None)
        }
        // Sign-in by a one-time phone code (ADR 0010 section 5): public.
        ("post", "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications") => (
            Nothing,
            "POST",
            "/v1/public/organizations/nobody/jobs/{j}/applications",
            None,
        ),
        (
            "get",
            "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-form",
        ) => (
            Nothing,
            "GET",
            "/v1/public/organizations/nobody/career-sites/nothing/talent-pool-form",
            None,
        ),
        (
            "post",
            "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
        ) => (
            Nothing,
            "POST",
            "/v1/public/organizations/nobody/career-sites/nothing/talent-pool-submissions",
            None,
        ),
        ("post", "/v1/public/organizations/{organization_slug}/application-codes") => (
            Nothing,
            "POST",
            "/v1/public/organizations/nobody/application-codes",
            Some(json!({ "confirmation_token": "nobody" })),
        ),
        ("post", "/v1/portal/codes") => (
            Nothing,
            "POST",
            "/v1/portal/codes",
            Some(json!({ "organization_slug": "nobody", "phone": "+14155550100" })),
        ),
        ("post", "/v1/portal/codes/verify") => (
            Nothing,
            "POST",
            "/v1/portal/codes/verify",
            Some(json!({ "challenge_token": "unknown", "code": "000000" })),
        ),
        ("post", "/v1/portal/codes/recover") => (
            Nothing,
            "POST",
            "/v1/portal/codes/recover",
            Some(json!({ "handle": "unknown", "code": "000000" })),
        ),
        ("post", "/v1/portal/codes/select") => (
            Nothing,
            "POST",
            "/v1/portal/codes/select",
            Some(json!({ "selection_token": "unknown" })),
        ),
        ("get", "/v1/portal/capabilities") => (
            Nothing,
            "GET",
            "/v1/portal/capabilities?organization_slug=nobody",
            None,
        ),
        ("get", "/v1/portal/me") => (Nothing, "GET", "/v1/portal/me", None),
        ("get", "/v1/portal/ai-evaluations") => (Nothing, "GET", "/v1/portal/ai-evaluations", None),
        ("get", "/v1/portal/applications") => (Nothing, "GET", "/v1/portal/applications", None),
        ("put", "/v1/portal/consents/{purpose}") => (
            Nothing,
            "PUT",
            "/v1/portal/consents/ai_scoring",
            Some(json!({ "action": "withdraw", "notice_version": 1, "notice_sha256": "x" })),
        ),
        ("get", "/v1/portal/consents/receipts/{consent_id}") => (
            Nothing,
            "GET",
            "/v1/portal/consents/receipts/00000000-0000-4000-8000-000000000000",
            None,
        ),
        ("get", "/v1/audit-logs") => (
            Organization(OrgPermission::PrivacyRead),
            "GET",
            "/v1/audit-logs",
            None,
        ),
        ("get", "/v1/ai-audit-logs") => (
            Organization(OrgPermission::PrivacyRead),
            "GET",
            "/v1/ai-audit-logs",
            None,
        ),
        // Decision B4: `privacy.manage`, never `privacy.read` alone.
        ("post", "/v1/ai-audit-logs/verify") => (
            Organization(OrgPermission::PrivacyManage),
            "POST",
            "/v1/ai-audit-logs/verify",
            None,
        ),
        // The `dpo` pack needs `privacy.read`; the `eu_ai_act` pack `privacy.manage` (its own
        // tests). The Community build refuses a caller who holds the permission.
        ("post", "/v1/compliance-exports") => (
            EnterpriseOrganization(OrgPermission::PrivacyRead),
            "POST",
            "/v1/compliance-exports",
            Some(json!({
                "pack": "dpo",
                "from": "2026-01-01T00:00:00Z",
                "to": "2026-02-01T00:00:00Z",
            })),
        ),
        ("get", "/v1/llm-credentials") => (
            Organization(OrgPermission::LlmCredentialsManage),
            "GET",
            "/v1/llm-credentials",
            None,
        ),
        ("put", "/v1/llm-credentials") => (
            Organization(OrgPermission::LlmCredentialsManage),
            "PUT",
            "/v1/llm-credentials",
            Some(json!({ "provider": "anthropic", "model": "m", "api_key": "sk-matrix" })),
        ),
        ("delete", "/v1/llm-credentials") => (
            Organization(OrgPermission::LlmCredentialsManage),
            "DELETE",
            "/v1/llm-credentials",
            None,
        ),
        // Async screening spec §7.1, §7.3, §7.4: `messaging.manage` (never a unit role) and the
        // job's screening questions behind `jobs.read` and `jobs.manage`.
        ("get", "/v1/messaging/accounts") => (
            Organization(OrgPermission::MessagingManage),
            "GET",
            "/v1/messaging/accounts",
            None,
        ),
        ("post", "/v1/messaging/accounts") => (
            Organization(OrgPermission::MessagingManage),
            "POST",
            "/v1/messaging/accounts",
            Some(json!({
                "kind": "whatsapp", "display_name": "Matrix {k}", "sender_id": "1{digits}",
                "provider_account_id": "2{digits}", "access_secret": "token-{k}",
                "webhook_secret": "secret-{k}",
            })),
        ),
        ("patch", "/v1/messaging/accounts/{account_id}") => (
            Organization(OrgPermission::MessagingManage),
            "PATCH",
            "/v1/messaging/accounts/{account}",
            Some(json!({ "display_name": "Renamed {k}" })),
        ),
        ("post", "/v1/messaging/accounts/{account_id}/disable") => (
            Organization(OrgPermission::MessagingManage),
            "POST",
            "/v1/messaging/accounts/{account}/disable",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings") => (
            Unit(UnitPermission::JobsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{j}/match-settings",
            None,
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings") => (
            Unit(UnitPermission::JobsManage),
            "PUT",
            "/v1/business-units/{u}/jobs/{j}/match-settings",
            Some(json!({
                "weights": { "overall_skill": 50, "recent_skill": 30, "seniority": 20 },
                "recency_window_months": 24, "seniority_level": null,
            })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking") => (
            Unit(UnitPermission::ApplicationsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{j}/ranking",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions") => (
            Unit(UnitPermission::JobsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{j}/screening-questions",
            None,
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions") => (
            Unit(UnitPermission::JobsManage),
            "PUT",
            "/v1/business-units/{u}/jobs/{j}/screening-questions",
            Some(
                json!({ "questions": [{ "text": "Why this role {k}?", "criteria": [{ "text": "Gives a reason" }] }] }),
            ),
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/screening/channels",
        ) => (
            Screening(UnitPermission::ApplicationsManage),
            "GET",
            "/v1/business-units/{u}/applications/{pa}/screening/channels",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
        ) => (
            Screening(UnitPermission::ApplicationsManage),
            "POST",
            "/v1/business-units/{u}/applications/{pa}/screening-sessions",
            Some(json!({})),
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
        ) => (
            Screening(UnitPermission::ScreeningRead),
            "GET",
            "/v1/business-units/{u}/applications/{pa}/screening-sessions",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/messages/{message_id}/audio",
        ) => (
            Screening(UnitPermission::ScreeningRead),
            "GET",
            "/v1/business-units/{u}/screening-sessions/00000000-0000-4000-8000-000000000000/messages/00000000-0000-4000-8000-000000000001/audio",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}") => (
            Screening(UnitPermission::ScreeningRead),
            "GET",
            "/v1/business-units/{u}/screening-sessions/00000000-0000-4000-8000-000000000000",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel",
        ) => (
            Screening(UnitPermission::ApplicationsManage),
            "POST",
            "/v1/business-units/{u}/screening-sessions/00000000-0000-4000-8000-000000000000/cancel",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient",
        ) => (
            Screening(UnitPermission::ScreeningManage),
            "POST",
            "/v1/business-units/{u}/screening-sessions/00000000-0000-4000-8000-000000000000/confirm-recipient",
            Some(json!({ "confirmation": true })),
        ),
        ("get", "/v1/portal/export") => (Nothing, "GET", "/v1/portal/export", None),
        ("post", "/v1/portal/requests") => (
            Nothing,
            "POST",
            "/v1/portal/requests",
            Some(json!({ "kind": "dispute", "message": "Please check my record." })),
        ),
        ("get", "/v1/portal/requests/{id}") => {
            (Nothing, "GET", "/v1/portal/requests/{review}", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export") => (
            StaffExport,
            "POST",
            "/v1/business-units/{u}/candidates/{c}/export",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/privacy-requests") => (
            Unit(UnitPermission::CandidatesManage),
            "GET",
            "/v1/business-units/{u}/privacy-requests",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve") => (
            Unit(UnitPermission::CandidatesManage),
            "POST",
            "/v1/business-units/{u}/privacy-requests/{review}/resolve",
            Some(json!({ "resolution": "confirmed", "response": "We checked the record." })),
        ),
        ("get", "/v1/privacy-requests") => (
            Organization(OrgPermission::PrivacyRead),
            "GET",
            "/v1/privacy-requests",
            None,
        ),
        // Erasure (consent and privacy spec §7.6). The portal erasure needs a portal session, so
        // a staff session gets `401`. The staff erasure is unconfirmed, so that a caller who may
        // erase gets `422` and the case's candidate keeps its data for the operations after it.
        ("post", "/v1/portal/erasure") => (
            Nothing,
            "POST",
            "/v1/portal/erasure",
            Some(json!({ "confirm": true })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure") => (
            StaffErasure,
            "POST",
            "/v1/business-units/{u}/candidates/{c}/erasure",
            Some(json!({ "confirm": false })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/recovery-code",
        ) => (
            StaffErasure,
            "POST",
            "/v1/business-units/{u}/candidates/{c}/recovery-code",
            Some(json!({
                "received_via": "phone_call", "received_on": "2026-11-30",
                "identity_checked": false, "phone_checked": true, "phone_revision": 0,
            })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/phone-enrollment",
        ) => (
            StaffErasure,
            "POST",
            "/v1/business-units/{u}/candidates/{c}/phone-enrollment",
            Some(json!({
                "received_via": "in_person", "received_on": "2026-11-30",
                "identity_checked": false, "phone_checked": true, "phone_revision": 0,
            })),
        ),
        ("get", "/v1/privacy/code-channel") => (
            Organization(OrgPermission::PrivacyRead),
            "GET",
            "/v1/privacy/code-channel",
            None,
        ),
        ("put", "/v1/privacy/code-channel") => (
            Organization(OrgPermission::PrivacyManage),
            "PUT",
            "/v1/privacy/code-channel",
            Some(json!({ "daily_ceiling": 100 })),
        ),
        ("get", "/v1/privacy/confirmation-emails") => (
            Organization(OrgPermission::PrivacyRead),
            "GET",
            "/v1/privacy/confirmation-emails",
            None,
        ),
        ("put", "/v1/privacy/confirmation-emails") => (
            Organization(OrgPermission::PrivacyManage),
            "PUT",
            "/v1/privacy/confirmation-emails",
            Some(json!({ "daily_ceiling": 100 })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/intake-drops") => (
            Unit(UnitPermission::ApplicationsRead),
            "GET",
            "/v1/business-units/{u}/jobs/{pj}/intake-drops",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents") => (
            Unit(UnitPermission::CandidatesManage),
            "POST",
            "/v1/business-units/{u}/candidates/{c}/documents",
            None,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document",
        ) => (
            Unit(UnitPermission::ApplicationsManage),
            "PUT",
            "/v1/business-units/{u}/applications/{pa}/resume-document",
            Some(json!({"document_id": "00000000-0000-0000-0000-000000000000"})),
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses",
        ) => (
            Unit(UnitPermission::CandidatesRead),
            "GET",
            "/v1/business-units/{u}/candidates/{c}/resume-parses",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}",
        ) => (
            Unit(UnitPermission::CandidatesRead),
            "GET",
            "/v1/business-units/{u}/candidates/{c}/resume-parses/00000000-0000-0000-0000-000000000000",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses",
        ) => (
            Unit(UnitPermission::CandidatesManage),
            "POST",
            "/v1/business-units/{u}/candidates/{c}/resume-parses",
            Some(json!({"document_id": "00000000-0000-0000-0000-000000000000"})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/imports") => (
            Unit(UnitPermission::ImportsManage),
            "POST",
            "/v1/business-units/{u}/imports",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/imports") => (
            Unit(UnitPermission::ImportsManage),
            "GET",
            "/v1/business-units/{u}/imports",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/imports/{import_id}") => (
            Unit(UnitPermission::ImportsManage),
            "GET",
            "/v1/business-units/{u}/imports/00000000-0000-0000-0000-000000000000",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/imports/{import_id}/values") => (
            Unit(UnitPermission::ImportsManage),
            "GET",
            "/v1/business-units/{u}/imports/00000000-0000-0000-0000-000000000000/values?column=0",
            None,
        ),
        ("put", "/v1/business-units/{business_unit_id}/imports/{import_id}/mapping") => (
            Unit(UnitPermission::ImportsManage),
            "PUT",
            "/v1/business-units/{u}/imports/00000000-0000-0000-0000-000000000000/mapping",
            Some(json!({ "expected_mapping_revision": 0, "mapping": { "fields": {} } })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/imports/{import_id}/commit") => (
            Unit(UnitPermission::ImportsManage),
            "POST",
            "/v1/business-units/{u}/imports/00000000-0000-0000-0000-000000000000/commit",
            Some(json!({ "expected_preview_revision": 0, "confirmation_version": 1 })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/imports/{import_id}/cancel") => (
            Unit(UnitPermission::ImportsManage),
            "POST",
            "/v1/business-units/{u}/imports/00000000-0000-0000-0000-000000000000/cancel",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/imports/{import_id}/rows") => (
            Unit(UnitPermission::ImportsManage),
            "GET",
            "/v1/business-units/{u}/imports/00000000-0000-0000-0000-000000000000/rows",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/imports/{import_id}/errors.csv") => (
            Unit(UnitPermission::ImportsManage),
            "GET",
            "/v1/business-units/{u}/imports/00000000-0000-0000-0000-000000000000/errors.csv",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/inbound-email") => (
            Unit(UnitPermission::CandidatesManage),
            "POST",
            "/v1/business-units/{u}/inbound-email",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review",
        ) => (
            Unit(UnitPermission::CandidatesManage),
            "POST",
            "/v1/business-units/{u}/candidates/{c}/documents/00000000-0000-0000-0000-000000000000/review",
            Some(json!({"decision": "reject"})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents") => (
            Unit(UnitPermission::CandidatesRead),
            "GET",
            "/v1/business-units/{u}/candidates/{c}/documents",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download",
        ) => (
            Unit(UnitPermission::CandidatesRead),
            "POST",
            "/v1/business-units/{u}/candidates/{c}/documents/00000000-0000-0000-0000-000000000000/download",
            None,
        ),
        ("post", "/v1/privacy/application-submission-erasures") => (
            Organization(OrgPermission::PrivacyManage),
            "POST",
            "/v1/privacy/application-submission-erasures",
            Some(json!({ "email": "matrix@example.com", "identity_checked": true })),
        ),
        ("put", "/v1/privacy/code-channel/today") => (
            Organization(OrgPermission::PrivacyManage),
            "PUT",
            "/v1/privacy/code-channel/today",
            Some(json!({ "today_ceiling": 500 })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal",
        ) => (
            StaffErasure,
            "POST",
            "/v1/business-units/{u}/candidates/{c}/consents/ai_scoring/withdrawal",
            Some(json!({
                "received_via": "letter", "received_on": "2026-11-30",
                "identity_checked": false,
            })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/privacy-requests/{id}/identity-check") => (
            StaffErasure,
            "POST",
            "/v1/business-units/{u}/privacy-requests/{review}/identity-check",
            Some(json!({ "identity_checked": false })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-requests",
        ) => (
            StaffErasure,
            "POST",
            "/v1/business-units/{u}/candidates/{c}/privacy-requests",
            Some(json!({
                "kind": "export", "received_via": "letter", "received_on": "2026-11-30",
                "identity_checked": false,
            })),
        ),
        ("post", "/v1/portal/requests/{id}/confirm") => (
            Nothing,
            "POST",
            "/v1/portal/requests/{review}/confirm",
            Some(json!({ "confirm": true })),
        ),
        ("get", "/v1/analytics/dashboards/{dashboard}") => (
            AnyUnit(UnitPermission::AnalyticsRead),
            "GET",
            "/v1/analytics/dashboards/executive",
            None,
        ),
        ("get", "/v1/analytics/drilldown") => (
            AnyUnit(UnitPermission::AnalyticsRead),
            "GET",
            "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=applied",
            None,
        ),
        ("get", "/v1/api-keys") => (
            Organization(OrgPermission::ApiKeysManage),
            "GET",
            "/v1/api-keys",
            None,
        ),
        ("post", "/v1/api-keys") => (
            Organization(OrgPermission::ApiKeysManage),
            "POST",
            "/v1/api-keys",
            Some(json!({ "name": "{k}", "grant": { "role": "admin" } })),
        ),
        ("get", "/v1/me/mcp-keys") => (
            Organization(OrgPermission::McpKeysManageOwn),
            "GET",
            "/v1/me/mcp-keys",
            None,
        ),
        ("post", "/v1/me/mcp-keys") => (
            OrganizationThenPassword(OrgPermission::McpKeysManageOwn),
            "POST",
            "/v1/me/mcp-keys",
            Some(json!({
                "name": "{k}",
                "current_password": "wrong password",
                // Thirty days after the test clock's start.
                "expires_at": "2026-12-30T10:00:00Z",
            })),
        ),
        ("delete", "/v1/me/mcp-keys/{mcp_key_id}") => (
            OrganizationLookup(OrgPermission::McpKeysManageOwn),
            "DELETE",
            "/v1/me/mcp-keys/00000000-0000-4000-8000-000000000000",
            None,
        ),
        ("get", "/v1/mcp-keys") => (
            Organization(OrgPermission::ApiKeysManage),
            "GET",
            "/v1/mcp-keys",
            None,
        ),
        ("delete", "/v1/mcp-keys/{mcp_key_id}") => (
            OrganizationLookup(OrgPermission::ApiKeysManage),
            "DELETE",
            "/v1/mcp-keys/00000000-0000-4000-8000-000000000000",
            None,
        ),
        ("get", "/v1/me/calendar-connection") => {
            (Nothing, "GET", "/v1/me/calendar-connection", None)
        }
        // No provider is configured, so a signed-in user gets `422`.
        ("post", "/v1/me/calendar-connection/authorize") => (
            Nothing,
            "POST",
            "/v1/me/calendar-connection/authorize",
            Some(json!({ "provider": "google" })),
        ),
        ("delete", "/v1/me/calendar-connection") => {
            (Nothing, "DELETE", "/v1/me/calendar-connection", None)
        }
        // Answers every caller with a redirect.
        ("get", "/v1/calendar/oauth/callback") => {
            (Nothing, "GET", "/v1/calendar/oauth/callback", None)
        }
        ("delete", "/v1/users/{user_id}/calendar-connection") => (
            Organization(OrgPermission::UsersManage),
            "DELETE",
            "/v1/users/{target}/calendar-connection",
            None,
        ),
        ("get", "/v1/me/scheduling-preferences") => {
            (Nothing, "GET", "/v1/me/scheduling-preferences", None)
        }
        ("put", "/v1/me/scheduling-preferences") => (
            Nothing,
            "PUT",
            "/v1/me/scheduling-preferences",
            Some(json!({
                "time_zone": "Etc/UTC",
                "weekly_hours": { "mon": [{ "start": "09:00", "end": "17:00" }] },
            })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/interviewer-pools") => (
            Unit(UnitPermission::SchedulingRead),
            "GET",
            "/v1/business-units/{u}/interviewer-pools",
            None,
        ),
        // Names no member, so a caller who may create gets `422`.
        ("post", "/v1/business-units/{business_unit_id}/interviewer-pools") => (
            Unit(UnitPermission::SchedulingManage),
            "POST",
            "/v1/business-units/{u}/interviewer-pools",
            Some(
                json!({ "name": "Panel {k}", "allocation": "round_robin", "member_user_ids": [] }),
            ),
        ),
        ("get", "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}") => (
            Unit(UnitPermission::SchedulingRead),
            "GET",
            "/v1/business-units/{u}/interviewer-pools/00000000-0000-4000-8000-000000000000",
            None,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}") => (
            Unit(UnitPermission::SchedulingManage),
            "PATCH",
            "/v1/business-units/{u}/interviewer-pools/00000000-0000-4000-8000-000000000000",
            Some(json!({})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive") => (
            Unit(UnitPermission::SchedulingManage),
            "POST",
            "/v1/business-units/{u}/interviewer-pools/00000000-0000-4000-8000-000000000000/archive",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links",
        ) => (
            Unit(UnitPermission::SchedulingRead),
            "GET",
            "/v1/business-units/{u}/applications/{pa}/scheduling-links",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links",
        ) => (
            Unit(UnitPermission::SchedulingManage),
            "POST",
            "/v1/business-units/{u}/applications/{pa}/scheduling-links",
            Some(
                json!({ "interviewer_user_id": "00000000-0000-4000-8000-000000000000", "title": "Talk", "duration_minutes": 30 }),
            ),
        ),
        ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend") => (
            Unit(UnitPermission::SchedulingManage),
            "POST",
            "/v1/business-units/{u}/scheduling-links/00000000-0000-4000-8000-000000000000/resend",
            Some(json!({})),
        ),
        ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share") => (
            Unit(UnitPermission::SchedulingManage),
            "POST",
            "/v1/business-units/{u}/scheduling-links/00000000-0000-4000-8000-000000000000/share",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel") => (
            Unit(UnitPermission::SchedulingManage),
            "POST",
            "/v1/business-units/{u}/scheduling-links/00000000-0000-4000-8000-000000000000/cancel",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/interviews",
        ) => (
            Unit(UnitPermission::SchedulingRead),
            "GET",
            "/v1/business-units/{u}/applications/{pa}/interviews",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/copilot",
        ) => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "POST",
            "/v1/business-units/{u}/applications/{pa}/recorded-interviews/copilot",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews",
        ) => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "GET",
            "/v1/business-units/{u}/applications/{pa}/recorded-interviews",
            None,
        ),
        ("get", "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}") => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "GET",
            "/v1/business-units/{u}/recorded-interviews/00000000-0000-4000-8000-000000000000",
            None,
        ),
        ("delete", "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}") => (
            Unit(UnitPermission::InterviewsManage),
            "DELETE",
            "/v1/business-units/{u}/recorded-interviews/00000000-0000-4000-8000-000000000000",
            None,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/speakers",
        ) => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "PUT",
            "/v1/business-units/{u}/recorded-interviews/00000000-0000-4000-8000-000000000000/speakers",
            Some(json!({"roles": [{"label": "Alex", "role": "candidate"}]})),
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/transcript",
        ) => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "GET",
            "/v1/business-units/{u}/recorded-interviews/00000000-0000-4000-8000-000000000000/transcript",
            None,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
        ) => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "PUT",
            "/v1/business-units/{u}/recorded-interviews/00000000-0000-4000-8000-000000000000/recording",
            None,
        ),
        (
            "delete",
            "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
        ) => (
            Unit(UnitPermission::InterviewsManage),
            "DELETE",
            "/v1/business-units/{u}/recorded-interviews/00000000-0000-4000-8000-000000000000/recording",
            None,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
        ) => (
            Unit(UnitPermission::InterviewsFeedbackWrite),
            "GET",
            "/v1/business-units/{u}/recorded-interviews/00000000-0000-4000-8000-000000000000/recording",
            None,
        ),
        // The window is refused, so a caller who may read gets `422` without a provider call.
        (
            "get",
            "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/availability",
        ) => (
            Unit(UnitPermission::SchedulingRead),
            "GET",
            "/v1/business-units/{u}/interviewer-pools/00000000-0000-4000-8000-000000000000/availability?from=2026-03-02T00:00:00Z&to=2026-03-02T00:00:00Z&duration_minutes=60",
            None,
        ),
        // Every signed-in user has their own proposals; a confirmation then checks the
        // permission of its gate, which `tests/gate_proposals.rs` covers.
        ("get", "/v1/me/gate-proposals") => (Nothing, "GET", "/v1/me/gate-proposals", None),
        ("post", "/v1/me/gate-proposals/{proposal_id}/confirm") => (
            Nothing,
            "POST",
            "/v1/me/gate-proposals/00000000-0000-4000-8000-000000000000/confirm",
            None,
        ),
        ("delete", "/v1/me/gate-proposals/{proposal_id}") => (
            Nothing,
            "DELETE",
            "/v1/me/gate-proposals/00000000-0000-4000-8000-000000000000",
            None,
        ),
        // Every signed-in user may speak to `/mcp`; each tool checks its own permission.
        ("post", "/mcp") => (
            Nothing,
            "POST",
            "/mcp",
            Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })),
        ),
        ("delete", "/v1/api-keys/{api_key_id}") => (
            Organization(OrgPermission::ApiKeysManage),
            "DELETE",
            "/v1/api-keys/{key}",
            None,
        ),
        ("get", "/v1/webhook-endpoints") => (
            Organization(OrgPermission::WebhooksManage),
            "GET",
            "/v1/webhook-endpoints",
            None,
        ),
        ("post", "/v1/webhook-endpoints") => (
            Organization(OrgPermission::WebhooksManage),
            "POST",
            "/v1/webhook-endpoints",
            Some(
                json!({ "url": "https://hooks.example.com/matrix", "events": ["job.approval_requested"] }),
            ),
        ),
        ("get", "/v1/webhook-endpoints/{endpoint_id}") => (
            Organization(OrgPermission::WebhooksManage),
            "GET",
            "/v1/webhook-endpoints/{wh}",
            None,
        ),
        ("patch", "/v1/webhook-endpoints/{endpoint_id}") => (
            Organization(OrgPermission::WebhooksManage),
            "PATCH",
            "/v1/webhook-endpoints/{wh}",
            Some(json!({ "description": "Matrix" })),
        ),
        ("delete", "/v1/webhook-endpoints/{endpoint_id}") => (
            Organization(OrgPermission::WebhooksManage),
            "DELETE",
            "/v1/webhook-endpoints/{whd}",
            None,
        ),
        ("post", "/v1/webhook-endpoints/{endpoint_id}/rotate-secret") => (
            Organization(OrgPermission::WebhooksManage),
            "POST",
            "/v1/webhook-endpoints/{wh}/rotate-secret",
            None,
        ),
        ("post", "/v1/webhook-endpoints/{endpoint_id}/test") => (
            Organization(OrgPermission::WebhooksManage),
            "POST",
            "/v1/webhook-endpoints/{wh}/test",
            None,
        ),
        ("get", "/v1/webhook-endpoints/{endpoint_id}/deliveries") => (
            Organization(OrgPermission::WebhooksManage),
            "GET",
            "/v1/webhook-endpoints/{wh}/deliveries",
            None,
        ),
        ("post", "/v1/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver") => (
            Organization(OrgPermission::WebhooksManage),
            "POST",
            "/v1/webhook-endpoints/{wh}/deliveries/{wd}/redeliver",
            None,
        ),
        _ => return None,
    })
}

fn documented_operations() -> Vec<(&'static str, String)> {
    let doc = serde_json::to_value(openapi::served_document()).unwrap();
    let mut operations = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in METHODS {
            if item.get(method).is_some() {
                operations.push((method, path.clone()));
            }
        }
    }
    operations
}

#[test]
fn every_documented_operation_has_a_requirement() {
    let missing: Vec<_> = documented_operations()
        .into_iter()
        .filter(|(method, path)| requirement(method, path).is_none())
        .collect();
    assert!(
        missing.is_empty(),
        "operations without a requirement: {missing:?}"
    );
}

/// Enterprise license spec §6.5, coverage (a): the operations the Community build refuses as
/// Enterprise features for their normal request are exactly those annotated
/// `x-enterprise-module`. The matrix below proves each requirement's answer, and fails on any
/// other operation that answers `enterprise-feature`. The invitation and membership routes
/// answer it only for a `client_reviewer` request, so they carry neither.
#[test]
fn the_enterprise_operations_are_exactly_the_annotated_ones() {
    let document = serde_json::to_value(ats_api::openapi::document()).expect("the document");
    let operations = documented_operations();
    let refused: Vec<_> = operations
        .iter()
        .filter(|(method, path)| {
            matches!(
                requirement(method, path),
                Some((
                    Requirement::EnterpriseFeature | Requirement::EnterpriseOrganization(_),
                    ..
                ))
            )
        })
        .collect();
    let annotated: Vec<_> = operations
        .iter()
        .filter(|(method, path)| {
            document["paths"][path.as_str()][*method]["x-enterprise-module"].is_string()
        })
        .collect();
    assert_eq!(annotated, refused);
}

/// The inbound relay key reaches one operation (resume matching spec §7.4; ADR 0016 A7). Every
/// other one refuses it, or ignores it as it ignores a request with no credential, and nothing
/// changes.
#[tokio::test]
async fn the_relay_key_reaches_one_operation() {
    let app = common::AuthApp::new().await;
    let org = common::team::org(&app, "acme").await;
    let unit = org.unit.to_string();
    let key = common::call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &org.owner_token,
        Some(json!({
            "name": "relay",
            "grant": { "role": "recruiter", "business_unit_id": unit },
            "inbound_email_relay": true,
        })),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let key = key.json()["key"].as_str().unwrap().to_owned();
    let before = stored(&app.pool).await;
    let nil = uuid::Uuid::nil().to_string();

    for (method, path) in documented_operations() {
        if path.ends_with("/inbound-email") {
            continue;
        }
        let (_, method, uri, body) = requirement(method, &path).expect("a requirement");
        let uri = ["{c}", "{rev}", "{target}", "{inv}", "{revoked}", "{key}"]
            .iter()
            .fold(uri.replace("{u}", &unit).replace("{k}", "1"), |uri, id| {
                uri.replace(id, &nil)
            });
        let send = |bearer: Option<&str>| {
            let mut request = axum::http::Request::builder().method(method).uri(&uri);
            if let Some(key) = bearer {
                request = request.header("authorization", format!("Bearer {key}"));
            }
            let body = body.as_ref().map_or_else(axum::body::Body::empty, |body| {
                request.headers_mut().unwrap().insert(
                    "content-type",
                    axum::http::HeaderValue::from_static("application/json"),
                );
                axum::body::Body::from(body.to_string())
            });
            let request = common::from_peer(request.body(body).unwrap(), common::PEER);
            common::send(&app.router, request)
        };
        let anonymous = send(None).await;
        let relayed = send(Some(&key)).await;
        assert!(
            relayed.status == 403
                || relayed.status == anonymous.status
                // The portal refuses any request that carries an `Authorization` header.
                || (path.starts_with("/v1/portal/") && relayed.status == 401),
            "{method} {path}: {} without a credential, {} with the relay key: {}",
            anonymous.status,
            relayed.status,
            relayed.text
        );
    }
    assert_eq!(stored(&app.pool).await, before);
}

/// A digest of the rows a request could have changed.
async fn stored(pool: &sqlx::PgPool) -> Vec<String> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut digests = Vec::new();
    for table in [
        "organizations",
        "business_units",
        "users",
        "candidates",
        "jobs",
        "applications",
        "candidate_documents",
        "inbound_email_receipts",
    ] {
        let sql = format!(
            "SELECT COALESCE(md5(string_agg(t::text, ',' ORDER BY t::text)), '') FROM {table} t"
        );
        digests.push(sqlx::query_scalar(&sql).fetch_one(&mut *tx).await.unwrap());
    }
    let keys = "SELECT md5(string_agg(concat_ws(',', id, name, revoked_at, inbound_email_relay), ';' ORDER BY id)) FROM api_keys";
    digests.push(sqlx::query_scalar(keys).fetch_one(&mut *tx).await.unwrap());
    tx.commit().await.unwrap();
    digests
}

#[derive(Debug, Clone)]
struct Case {
    tenant: TenantSpec,
    user: usize,
    unit: usize,
}

fn case() -> impl Strategy<Value = Case> {
    (world::tenant(), 0usize..4, 0usize..3).prop_map(|(tenant, user, unit)| Case {
        tenant,
        user,
        unit,
    })
}

async fn run_case(app: &common::AuthApp, case: Case, n: u32) {
    let tenant = world::create(&app.pool, &case.tenant).await;
    let user = &tenant.users[case.user % tenant.users.len()];
    let unit = &tenant.units[case.unit % tenant.units.len()];
    let mut archived = unit.archived;
    let roles: Vec<BusinessUnitRole> = user.memberships.values().copied().collect();
    let holds = |permission| spec_matrix::user_holds(user.role, &roles, permission);
    let membership = user.memberships.get(&unit.id).copied();
    // A member user and a pending member invitation that the team operations act on.
    let target = ats_core::testing::insert_user(
        &app.pool,
        tenant.id,
        &format!("target-{n}@example.com"),
        ats_core::auth::OrgRole::Member,
        None,
    )
    .await;
    let candidate = ats_core::testing::insert_candidate(
        &app.pool,
        tenant.id,
        unit.id,
        tenant.users[0].id,
        "Matrix Candidate",
        &format!("candidate-{n}@example.com"),
        common::start_time(),
    )
    .await;
    let (job, _) = ats_core::jobs::testing::insert_job(
        &app.pool,
        tenant.id,
        unit.id,
        tenant.users[0].id,
        "Matrix Job",
        common::start_time(),
    )
    .await;
    // The job's screening questions, so that reading them succeeds when the role may. The
    // tenant's SMS account is the one the matrix changes and disables; the matrix creates a
    // WhatsApp one.
    let mut tx = ats_core::testing::tenant_tx(&app.pool, tenant.id).await;
    let questions = ats_core::messaging::screening::validate(vec![
        ats_core::messaging::screening::QuestionInput {
            text: "Why this role?".to_owned(),
            criteria: vec![ats_core::messaging::screening::CriterionInput {
                id: None,
                text: "Gives a reason".to_owned(),
            }],
            ..Default::default()
        },
    ])
    .expect("valid questions");
    ats_core::repo::screening_question_sets::save(
        &mut tx,
        unit.id,
        job,
        &questions,
        common::start_time(),
    )
    .await
    .expect("store the questions")
    .expect("the job's set");
    let account = tenant.account;
    tx.commit().await.expect("commit");
    // The world publishes a site in the first unit, whose slug is then fixed.
    let (site_slug, published) = if unit.id == tenant.units[0].id {
        (
            tenant.career_site_slug.clone(),
            json!(tenant.career_site_revision),
        )
    } else {
        ("matrix-site".to_owned(), Value::Null)
    };
    let revision =
        career_site_revision(app, tenant.id, unit.id, tenant.users[0].id, &site_slug).await;
    let pipeline = ats_core::testing::pipeline::insert_application(
        &app.pool,
        tenant.id,
        unit.id,
        candidate,
        tenant.users[0].id,
        common::start_time(),
    )
    .await;
    ats_core::jobs::testing::set_job_status(
        &app.pool,
        ats_core::ids::JobId::from_uuid(pipeline.job_id),
        ats_core::jobs::JobStatus::Open,
        common::start_time(),
    )
    .await;
    let mut tx = ats_core::testing::tenant_tx(&app.pool, tenant.id).await;
    ats_core::scorecards::templates::put(
        &mut tx,
        unit.id,
        ats_core::ids::JobId::from_uuid(pipeline.job_id),
        ats_core::ids::PipelineStageId::from_uuid(pipeline.interview_stage_id),
        vec![ats_core::jobs::drafts::AttributeInput {
            id: None,
            name: "Communication".into(),
            description: String::new(),
            criterion_id: None,
        }],
        common::start_time(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut invitations = Vec::new();
    for kind in ["resent", "revoked"] {
        let (invitation, _) = ats_core::testing::insert_invitation(
            &app.pool,
            tenant.id,
            tenant.users[0].id,
            &format!("{kind}-{n}@example.com"),
            ats_core::auth::OrgRole::Member,
            &[],
            common::start_time(),
        )
        .await;
        invitations.push(invitation.to_string());
    }
    let (_, portal) = common::portal::insert_portal_session(
        &app.pool,
        tenant.id,
        unit.id,
        candidate,
        "matrix@ats.veytor.test",
        common::start_time(),
    )
    .await;
    let review = common::portal::portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        portal.cookie_value(),
        Some(json!({ "kind": "dispute", "message": "Please review my data." })),
    )
    .await;
    assert_eq!(review.status, 201, "{}", review.text);
    let review = review.json()["id"].as_str().unwrap().to_owned();

    // A stored LLM configuration, so that reading it succeeds when the role may.
    let valid = ats_core::llm_credentials::validate(ats_core::llm_credentials::CredentialsInput {
        provider: "ollama".to_owned(),
        model: format!("model-{n}"),
        ..Default::default()
    })
    .expect("a valid configuration");
    let mut tx = ats_core::testing::tenant_tx(&app.pool, tenant.id).await;
    ats_core::privacy::notice::on_created(
        &mut tx,
        &ats_core::testing::digest_keys(),
        unit.id,
        candidate,
        None,
        false,
        None,
        &ats_core::privacy::notice::AuditContext {
            actor: ats_core::privacy::audit::Actor::System,
            trace_id: None,
        },
        common::start_time(),
    )
    .await
    .expect("store an outstanding notice for the matrix");
    ats_core::llm_credentials::save(
        &mut tx,
        None,
        valid,
        tenant.users[0].id,
        common::start_time(),
    )
    .await
    .expect("store LLM credentials");
    tx.commit().await.expect("commit");

    // A webhook endpoint with a finished delivery to redeliver, and another one to delete.
    let [webhook, deleted_webhook, event, delivery] = [(); 4].map(|()| uuid::Uuid::new_v4());
    let mut tx = ats_core::testing::tenant_tx(&app.pool, tenant.id).await;
    let creator = tenant.users[0].id.as_uuid();
    let endpoint = "INSERT INTO webhook_endpoints (id, organization_id, url, events, \
        secret_ciphertext, secret_rotated_at, created_by, created_at, updated_by, updated_at) \
        VALUES ($1, talvoro_current_organization(), 'https://hooks.example.com/matrix', \
        ARRAY['job.approval_requested'], '\\x00', now(), $2, now(), $2, now())";
    let finished = "INSERT INTO webhook_deliveries (id, organization_id, endpoint_id, event_id, \
        status, attempts, created_at) \
        VALUES ($1, talvoro_current_organization(), $2, \
        (SELECT id FROM webhook_events LIMIT 1), 'succeeded', 1, now())";
    for (sql, first, second) in [
        (endpoint, webhook, creator),
        (endpoint, deleted_webhook, creator),
        (
            "INSERT INTO webhook_events (id, organization_id, type, data, created_at) \
             SELECT $1, talvoro_current_organization(), 'webhook.test', '{}', now() \
             WHERE $2::uuid IS NOT NULL",
            event,
            creator,
        ),
        (finished, delivery, webhook),
    ] {
        ats_core::testing::try_execute(&mut tx, sql, first, second)
            .await
            .expect("insert the webhook fixtures");
    }
    tx.commit().await.expect("commit");

    let pipeline_placeholders = |text: &str| {
        text.replace("{pj}", &pipeline.job_id.to_string())
            .replace("{pa}", &pipeline.application_id.to_string())
            .replace("{ps}", &pipeline.applied_stage_id.to_string())
            .replace("{pt}", &pipeline.interview_stage_id.to_string())
            .replace("{pterminal}", &pipeline.applied_stage_id.to_string())
            .replace("{c}", &candidate.to_string())
    };

    for (i, (method, path)) in documented_operations().into_iter().enumerate() {
        let (needs, verb, uri, body) = requirement(method, &path).expect("a requirement");
        // An operation that changes a job's status gets a fresh draft job of its own.
        let (fresh_job, fresh_opening) = if uri.contains("{jx}") {
            let (job, opening) = ats_core::jobs::testing::insert_job(
                &app.pool,
                tenant.id,
                unit.id,
                tenant.users[0].id,
                "Matrix Transition Job",
                common::start_time(),
            )
            .await;
            (job.to_string(), opening.to_string())
        } else {
            (String::new(), String::new())
        };
        let uri = pipeline_placeholders(uri)
            .replace("{jx}", &fresh_job)
            .replace("{ox}", &fresh_opening)
            .replace("{u}", &unit.id.to_string())
            .replace("{j}", &job.to_string())
            .replace("{target}", &target.to_string())
            .replace("{inv}", &invitations[0])
            .replace("{revoked}", &invitations[1])
            .replace("{review}", &review)
            .replace("{key}", &tenant.api_key.to_string())
            .replace("{wh}", &webhook.to_string())
            .replace("{whd}", &deleted_webhook.to_string())
            .replace("{wd}", &delivery.to_string())
            .replace("{account}", &account.to_string())
            .replace("{rev}", &revision.to_string());
        let body = body.map(|body| {
            let text = pipeline_placeholders(&body.to_string())
                .replace("{n}", &format!("Unit {n}-{i}"))
                .replace("{digits}", &format!("{n:06}{i:03}"))
                .replace("{k}", &format!("k{n}x{i}"))
                .replace("{slug}", &site_slug)
                .replace("\"{published}\"", &published.to_string());
            serde_json::from_str(&text).unwrap()
        });
        let token = common::session_for(&app.pool, tenant.id, user.id).await;
        // An authorized stream never finishes. Inspect its handshake and first frame.
        let response = if matches!(needs, Requirement::LiveBoard) {
            use http_body_util::BodyExt;
            use tower::ServiceExt;
            let request = common::session_request(verb, &uri, Some(&token), None);
            let mut stream = app.router.clone().oneshot(request).await.unwrap();
            let bytes = if stream.status().is_success() {
                assert_eq!(stream.headers()["content-type"], "text/event-stream");
                let frame = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    stream.body_mut().frame(),
                )
                .await
                .expect("initial event")
                .unwrap()
                .unwrap()
                .into_data()
                .unwrap();
                assert!(
                    std::str::from_utf8(&frame)
                        .unwrap()
                        .contains("event: resync")
                );
                frame
            } else {
                stream.body_mut().collect().await.unwrap().to_bytes()
            };
            common::TestResponse {
                status: stream.status(),
                headers: stream.headers().clone(),
                text: String::from_utf8(bytes.to_vec()).unwrap(),
            }
        } else {
            common::call(&app.router, verb, &uri, &token, body).await
        };
        let diagnostic = if uri == "/v1/api-keys" && response.status == 201 {
            "[creation response redacted]"
        } else {
            &response.text
        };
        let what = format!(
            "{verb} {uri} as {:?} with {:?} (unit archived: {archived}): {} {}",
            user.role, user.memberships, response.status, diagnostic
        );
        // A membership in an archived unit counts neither for an organization permission of its
        // own nor for "a permission in some unit".
        let active: Vec<BusinessUnitRole> = user
            .memberships
            .iter()
            .filter(|(id, _)| {
                if **id == unit.id {
                    !archived
                } else {
                    tenant.units.iter().any(|u| u.id == **id && !u.archived)
                }
            })
            .map(|(_, role)| *role)
            .collect();
        let holds = |permission| {
            if permission == OrgPermission::McpKeysManageOwn {
                spec_matrix::user_holds(user.role, &active, permission)
            } else {
                holds(permission)
            }
        };
        match needs {
            Requirement::Nothing => assert_ne!(response.status, 403, "{what}"),
            Requirement::EnterpriseFeature => assert_eq!(response.status, 403, "{what}"),
            // Every check passed: the operation itself succeeds.
            Requirement::Organization(permission) if holds(permission) => {
                assert!(response.status.is_success(), "{what}");
            }
            Requirement::Organization(permission) | Requirement::OrganizationLookup(permission) => {
                assert_eq!(response.status == 403, !holds(permission), "{what}");
            }
            Requirement::OrganizationThenPassword(permission) => {
                let denied =
                    response.status == 403 && response.json()["code"] != "password-required";
                assert_eq!(denied, !holds(permission), "{what}");
            }
            Requirement::EnterpriseOrganization(permission) => {
                assert_eq!(response.status, 403, "{what}");
                let expected = if holds(permission) {
                    "urn:talvoro:problem:enterprise-feature"
                } else {
                    "urn:talvoro:problem:forbidden"
                };
                assert_eq!(response.json()["type"], expected, "{what}");
            }
            Requirement::AnyUnit(permission) => {
                let allowed = spec_matrix::user_holds_in(user.role, None, permission)
                    || active
                        .iter()
                        .any(|role| spec_matrix::user_holds_in(user.role, Some(*role), permission));
                assert_eq!(response.status, if allowed { 200 } else { 403 }, "{what}");
            }
            Requirement::LiveBoard => {
                let allowed =
                    |permission| spec_matrix::user_holds_in(user.role, membership, permission);
                let expected = if archived || !allowed(UnitPermission::BusinessUnitRead) {
                    404
                } else if !allowed(UnitPermission::ApplicationsRead) {
                    403
                } else {
                    200
                };
                assert_eq!(response.status, expected, "{what}");
            }
            Requirement::Unit(permission) => {
                if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    assert_eq!(response.status, 404, "{what}");
                } else {
                    let allowed = spec_matrix::user_holds_in(user.role, membership, permission);
                    assert_eq!(response.status == 403, !allowed, "{what}");
                    if allowed {
                        // A resolution updates an existing request. Other unit-scoped
                        // POSTs create a resource.
                        let expected = match (verb, path.as_str()) {
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/talent-pool/search"
                                | "/v1/business-units/{business_unit_id}/talent-pool/lookup"
                                | "/v1/business-units/{business_unit_id}/talent-pool/natural-search",
                            ) => 200,
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve",
                            ) => 200,
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish",
                            ) => 200,
                            // The AI Job Architect answers 200 with a proposal (§7.7).
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect",
                            ) => 200,
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
                            ) => 200,
                            // The matrix names no stored cluster.
                            (_, path) if path.contains("/spam-clusters/{cluster_id}") => 404,
                            // The matrix names no stored suggestion.
                            (_, path) if path.contains("/rediscovery-suggestions/") => 404,
                            // The matrix names no stored document.
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download"
                                | "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review",
                            ) => 404,
                            // The matrix sends no file, and names no stored document or parse.
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents",
                            ) => 415,
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses",
                            )
                            | (
                                "PUT",
                                "/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document",
                            ) => 422,
                            // The matrix sends no file, and names no stored import.
                            ("POST", "/v1/business-units/{business_unit_id}/imports") => 415,
                            (
                                "GET",
                                "/v1/business-units/{business_unit_id}/imports/{import_id}"
                                | "/v1/business-units/{business_unit_id}/imports/{import_id}/values"
                                | "/v1/business-units/{business_unit_id}/imports/{import_id}/rows"
                                | "/v1/business-units/{business_unit_id}/imports/{import_id}/errors.csv",
                            )
                            | (
                                "PUT",
                                "/v1/business-units/{business_unit_id}/imports/{import_id}/mapping",
                            )
                            | (
                                "POST",
                                "/v1/business-units/{business_unit_id}/imports/{import_id}/commit"
                                | "/v1/business-units/{business_unit_id}/imports/{import_id}/cancel",
                            ) => 404,
                            // The matrix sends no message.
                            ("POST", "/v1/business-units/{business_unit_id}/inbound-email") => 422,
                            (
                                "GET",
                                "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}",
                            ) => 404,
                            ("POST", "/v1/business-units/{business_unit_id}/interviewer-pools") => {
                                422
                            }
                            // The matrix asks for an empty window.
                            (
                                "GET",
                                "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/availability",
                            ) => 422,
                            // The matrix names no stored pool.
                            (
                                _,
                                "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}"
                                | "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive",
                            ) => 404,
                            // The matrix names no stored interviewer and no stored link.
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links"
                                | "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend"
                                | "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share"
                                | "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel",
                            ) => 404,
                            // The matrix sends no multipart body, and the application has no interviews.
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/copilot",
                            ) => 415,
                            (
                                "GET",
                                "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews",
                            ) => 200,
                            (_, path) if path.contains("/recorded-interviews") => 404,
                            // Nor a booked interview.
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/interviews/{event_id}/cancel",
                            ) => 404,
                            // A job of an archived unit takes no applications, so it gets no link.
                            (
                                "POST",
                                "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links",
                            ) if archived => 409,
                            ("POST", path)
                                if path.ends_with("/resend") || path.ends_with("/share") =>
                            {
                                503
                            }
                            (_, path) if path.contains("/assessment-submissions/") => 404,
                            // The matrix names no stored assessment template.
                            ("POST", path) if path.ends_with("/assessments") => 503,
                            ("GET", path) if path.ends_with("/assessments") => 404,
                            (_, path) if path.contains("/assessment-templates/{template_id}") => {
                                404
                            }
                            (
                                "DELETE",
                                "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
                            ) => 204,
                            ("POST", _) => 201,
                            _ => 200,
                        };
                        assert_eq!(response.status, expected, "{what}");
                    }
                }
            }
            Requirement::Screening(permission) => {
                if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    assert_eq!(response.status, 404, "{what}");
                } else {
                    let allowed = spec_matrix::user_holds_in(user.role, membership, permission);
                    assert_eq!(response.status == 403, !allowed, "{what}");
                }
            }
            Requirement::OutreachPii(permission) => {
                if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    assert_eq!(response.status, 404, "{what}");
                } else {
                    let allowed = spec_matrix::user_holds_in(user.role, membership, permission)
                        && spec_matrix::user_holds_in(
                            user.role,
                            membership,
                            UnitPermission::CandidatesPiiRead,
                        );
                    assert_eq!(response.status == 403, !allowed, "{what}");
                }
            }
            Requirement::UnitTransition(permission) => {
                if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    assert_eq!(response.status, 404, "{what}");
                } else {
                    let allowed = spec_matrix::user_holds_in(user.role, membership, permission);
                    assert_eq!(response.status == 403, !allowed, "{what}");
                }
            }
            Requirement::OfferDecision => {
                if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    assert_eq!(response.status, 404, "{what}");
                } else {
                    let allowed = spec_matrix::user_holds_in(
                        user.role,
                        membership,
                        UnitPermission::OffersApprove,
                    );
                    assert_eq!(response.status == 403, !allowed, "{what}");
                }
            }
            Requirement::ScorecardRead => {
                let expected = if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    404
                } else if spec_matrix::user_holds_in(
                    user.role,
                    membership,
                    UnitPermission::ScorecardsReadAll,
                ) {
                    200
                } else if !spec_matrix::user_holds_in(
                    user.role,
                    membership,
                    UnitPermission::BusinessUnitRead,
                ) || spec_matrix::user_holds_in(
                    user.role,
                    membership,
                    UnitPermission::ApplicationsRead,
                ) {
                    403
                } else {
                    404
                };
                assert_eq!(response.status, expected, "{what}");
            }
            Requirement::ScorecardSubmit => {
                if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    assert_eq!(response.status, 404, "{what}");
                } else {
                    assert_eq!(response.status, 403, "{what}");
                    let expected = if spec_matrix::user_holds_in(
                        user.role,
                        membership,
                        UnitPermission::InterviewsFeedbackWrite,
                    ) {
                        "urn:talvoro:problem:not-a-panelist"
                    } else {
                        "urn:talvoro:problem:forbidden"
                    };
                    assert_eq!(response.json()["type"], expected, "{what}");
                }
            }
            Requirement::StaffErasure => {
                let expected = if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    404
                } else if holds(OrgPermission::PrivacyManage) {
                    422
                } else {
                    403
                };
                assert_eq!(response.status, expected, "{what}");
            }
            Requirement::StaffExport => {
                let expected = if archived && !holds(OrgPermission::BusinessUnitsManage) {
                    404
                } else if holds(OrgPermission::PrivacyManage) {
                    200
                } else {
                    403
                };
                assert_eq!(response.status, expected, "{what}");
            }
        }
        if response.status == 403
            && !matches!(
                needs,
                Requirement::EnterpriseOrganization(_) | Requirement::ScorecardSubmit
            )
        {
            assert_eq!(
                response.json()["type"],
                match needs {
                    Requirement::EnterpriseFeature => "urn:talvoro:problem:enterprise-feature",
                    // A caller who cannot read the unit is refused by the unit scope itself.
                    Requirement::OfferDecision
                        if spec_matrix::user_holds_in(
                            user.role,
                            membership,
                            UnitPermission::BusinessUnitRead,
                        ) =>
                    {
                        "urn:talvoro:problem:not-an-approver"
                    }
                    _ => "urn:talvoro:problem:forbidden",
                },
                "{what}"
            );
        }
        if response.status == 200 {
            match (method, path.as_str()) {
                ("post", "/v1/business-units/{business_unit_id}/archive") => archived = true,
                ("post", "/v1/business-units/{business_unit_id}/unarchive") => archived = false,
                _ => {}
            }
        }
    }
}

#[test]
fn forbidden_exactly_when_the_matrix_denies() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let email = std::sync::Arc::new(ats_core::email::RecordingEmailSender::new());
    let mut app = runtime.block_on(common::AuthApp::with_email(email));
    // The generated users hold `client_reviewer` memberships. The matrix proves what that role
    // may do, so the license allows its module; inert memberships are `inert_reviewers.rs`.
    // Every Enterprise route still answers from the Community implementations.
    app.license_white_label();
    runtime.block_on(common::assert_rls_applies(&app.pool));
    let mut runner = TestRunner::new(Config {
        cases: 64,
        failure_persistence: None,
        ..Config::default()
    });
    let counter = AtomicU32::new(0);
    let result = runner.run(&case(), |case| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        runtime.block_on(run_case(&app, case, n));
        Ok(())
    });
    if let Err(err) = result {
        panic!("{err}");
    }
}

/// A draft revision of a unit that has its career site slug, so that reading and publishing it
/// succeed when the role may.
async fn career_site_revision(
    app: &common::AuthApp,
    organization: ats_core::ids::OrganizationId,
    unit: ats_core::ids::BusinessUnitId,
    author: ats_core::ids::UserId,
    slug: &str,
) -> ats_core::ids::CareerSiteRevisionId {
    use ats_core::career_site::revisions::{self, NewDraft};

    let document = serde_json::from_str(include_str!(
        "../../ats-core/src/career_site/fixtures/generate.en-US.json"
    ));
    let mut document: serde_json::Value = document.expect("the fixture is JSON");
    document["theme"]["logo_url"] = serde_json::Value::Null;
    let mut tx = ats_core::testing::tenant_tx(&app.pool, organization).await;
    ats_core::repo::business_units::set_career_site_slug(&mut tx, unit, slug)
        .await
        .expect("the slug");
    let revision = revisions::insert(
        &mut tx,
        NewDraft {
            unit,
            parent_revision_id: None,
            language: ats_core::jobs::JobLanguage::EnUs,
            document: serde_json::from_value(document).expect("a document"),
            prompt: None,
            author,
            actor: ats_core::privacy::audit::Actor::User(author),
            trace_id: None,
            at: common::start_time(),
        },
    )
    .await
    .expect("a draft");
    tx.commit().await.expect("commit");
    revision.id
}
