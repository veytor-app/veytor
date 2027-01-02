//! The tenant switches that end every case of the operation property (ATS-001 S4 AC 5).
//!
//! Each case runs on a router and pool of its own, and its generated requests all come from
//! one caller. So a route that kept an earlier caller's tenant scope (on a pooled connection,
//! in router state, or in a `static`) would only show when callers of different organizations
//! take turns on the same router and pool. That is what this pass does: owners of two
//! organizations of the case take every step of [`SWITCH_STEPS`] in turn, on their own
//! organization's data, so every documented write runs once for each organization right after
//! the other organization ran it.
//!
//! After each request:
//! - the answer has the expected status and, where it names an organization, the caller's own
//!   ID, name and slug (names are tracked across renames);
//! - no answer contains an ID of another organization, or an ID the other owner's steps created;
//! - every organization's stored name, slug and cap are the expected ones, so a rename persisted and
//!   reached no other organization;
//! - the row the step created or changed is stored under the caller's organization, read in
//!   system scope, with the intended new value, deletion or revocation;
//! - a step that mails a link produced exactly one new message, to the expected recipient and
//!   naming the caller's organization, whose token matches the stored row;
//! - no row of another organization changed (the digest of every tenant table).
//! - on the single-connection pass, after each step the one physical connection, outside any
//!   transaction, has neutral tenant and system settings, and it is still the backend recorded
//!   before the pass;
//! - the candidate export's collections are exactly the candidate's stored rows;
//! - a scheduled erasure withdraws the candidate's latest AI-scoring consent; a password change
//!   stores a hash that verifies the new password and no longer verifies the previous one.
//!
//! The pass runs twice per case on fresh switch fixtures over the case's organizations: once on
//! a pool of one physical connection with the owners in reverse order, so a tenant scope left
//! on a connection surely reaches the next caller, and once on the shared pool in the original
//! order. Every fixture and response-subrecord ID the first pass created for the other caller
//! stays in this caller's foreign-ID set in the second pass, so a shared-pool response cannot
//! return a peer row of the first pass unnoticed. (The caller's own first-pass rows are its
//! own organization's and legitimately appear, e.g. its units in `/v1/me`.)
//! The organizations' AI audit chains are seeded to distinct counts and heads before
//! either pass, so the verification step can tell the two chains apart.
//!
//! A database-free test checks that every documented write is a step or an explicit exclusion
//! ([`SWITCH_EXCLUSIONS`]), so a later slice cannot add a write without extending the pass.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ats_api::background::BackgroundTasks;
use ats_core::auth::link_token::LinkToken;
use ats_core::auth::password::{
    Argon2Passwords, ITERATIONS, MEMORY_KIB, PARALLELISM, PasswordHasher, hash_with_params,
};
use ats_core::email::{RecordedEmail, RecordingEmailSender};
use ats_core::ids::{BusinessUnitId, UserId};
use ats_core::testing::TenantDigest;
use axum::Router;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use super::operations::{assert_others_unchanged, documented_operations, next_peer};
use crate::common::world::Tenant;
use crate::common::{self, AuthApp, TestResponse};

/// The steps of the pass, in order: one documented operation each, its path as documented. A
/// step's request fills the path's parameters from what the caller's earlier steps created.
pub const SWITCH_STEPS: [(&str, &str); 144] = [
    ("get", "/v1/organization"),
    ("patch", "/v1/organization"),
    ("get", "/v1/me"),
    ("post", "/v1/business-units"),
    ("patch", "/v1/business-units/{business_unit_id}"),
    ("post", "/v1/business-units/{business_unit_id}/archive"),
    ("post", "/v1/business-units/{business_unit_id}/unarchive"),
    ("put", "/v1/me/scheduling-preferences"),
    ("delete", "/v1/me/calendar-connection"),
    (
        "post",
        "/v1/business-units/{business_unit_id}/interviewer-pools",
    ),
    (
        "patch",
        "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive",
    ),
    ("post", "/v1/business-units/{business_unit_id}/candidates"),
    (
        "patch",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/talent-pool/search",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/talent-pool/lookup",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/talent-pool/natural-search",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/assessment-templates",
    ),
    (
        "patch",
        "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}",
    ),
    ("post", "/v1/business-units/{business_unit_id}/jobs"),
    (
        "patch",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
    ),
    (
        "delete",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications",
    ),
    ("post", ASSESSMENTS),
    (
        "post",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/resend",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/share",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/cancel",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive",
    ),
    // While the job is open.
    ("post", IMPORT_PROFILE),
    ("put", UPDATE_PROFILE),
    ("post", ADD_PROSPECT),
    ("post", CREATE_SEQUENCE),
    ("patch", EDIT_SEQUENCE),
    ("post", PREVIEW_SEQUENCE),
    ("post", ACTIVATE_SEQUENCE),
    ("post", ARCHIVE_SEQUENCE),
    ("post", DISMISS_PROSPECT),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links",
    ),
    (
        "get",
        "/v1/business-units/{business_unit_id}/referral-links",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links",
    ),
    ("post", COPILOT),
    ("put", SPEAKERS),
    ("delete", RECORDED_INTERVIEW),
    ("post", REVIEW_SPAM),
    (
        "post",
        "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/offers",
    ),
    (
        "patch",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/recall",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/reject",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/reopen",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/send",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/share",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/withdraw",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel",
    ),
    // A corrected email marks the session, which the next step confirms.
    (
        "patch",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages",
    ),
    (
        "patch",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/close",
    ),
    ("patch", "/v1/business-units/{business_unit_id}/career-site"),
    (
        "post",
        "/v1/business-units/{business_unit_id}/career-site/revisions",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/career-site/revisions/generate",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish",
    ),
    ("post", "/v1/invitations"),
    ("post", "/v1/invitations/{invitation_id}/resend"),
    ("delete", "/v1/invitations/{invitation_id}"),
    ("post", "/v1/invitations/lookup"),
    ("post", "/v1/invitations/accept"),
    ("patch", "/v1/users/{user_id}"),
    ("put", "/v1/users/{user_id}/memberships"),
    ("post", "/v1/users/{user_id}/deactivate"),
    ("post", "/v1/users/{user_id}/reactivate"),
    ("delete", "/v1/users/{user_id}/calendar-connection"),
    ("post", "/v1/api-keys"),
    ("delete", "/v1/api-keys/{api_key_id}"),
    ("post", "/v1/me/mcp-keys"),
    ("get", "/v1/me/mcp-keys"),
    ("delete", "/v1/me/mcp-keys/{mcp_key_id}"),
    // A second key, for the administrator's routes.
    ("post", "/v1/me/mcp-keys"),
    ("get", "/v1/mcp-keys"),
    ("delete", "/v1/mcp-keys/{mcp_key_id}"),
    ("post", "/mcp"),
    ("post", "/v1/webhook-endpoints"),
    ("patch", "/v1/webhook-endpoints/{endpoint_id}"),
    ("post", "/v1/webhook-endpoints/{endpoint_id}/rotate-secret"),
    ("post", "/v1/webhook-endpoints/{endpoint_id}/test"),
    ("delete", "/v1/webhook-endpoints/{endpoint_id}"),
    ("put", "/v1/llm-credentials"),
    ("delete", "/v1/llm-credentials"),
    ("put", "/v1/sso/oidc"),
    ("delete", "/v1/sso/oidc"),
    ("post", "/v1/auth/sso/start"),
    ("post", "/v1/messaging/accounts"),
    ("patch", "/v1/messaging/accounts/{account_id}"),
    ("post", "/v1/messaging/accounts/{account_id}/disable"),
    ("post", "/v1/ai-audit-logs/verify"),
    ("post", "/v1/portal/links"),
    ("post", "/v1/portal/sessions"),
    ("put", "/v1/portal/consents/{purpose}"),
    ("post", "/v1/portal/requests"),
    ("post", "/v1/portal/erasure"),
    ("delete", "/v1/portal/sessions/current"),
    (
        "post",
        "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure",
    ),
    ("post", "/v1/me/password"),
    ("post", "/v1/auth/password-reset"),
    ("post", "/v1/auth/password-reset/confirm"),
    ("post", "/v1/auth/sessions"),
    // With the session the sign-in set.
    ("get", "/v1/me"),
    ("delete", "/v1/auth/sessions/current"),
];

/// Documented write operations the pass leaves out, with a one-line reason each. Every write of
/// the document is a step today.
pub const SWITCH_EXCLUSIONS: &[(&str, &str, &str)] = &[
    (
        "put",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
        "Requires streaming object storage. The operations pass covers foreign IDs and the recording tests cover both stores.",
    ),
    (
        "delete",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
        "Requires an attached recording. The operations pass covers foreign IDs and the recording tests cover exact-key deletion.",
    ),
    (
        "post",
        "/v1/assessments/current/start",
        "The runner uses an issuance token instead of a staff session. assessment_runner exercises the live start.",
    ),
    (
        "put",
        "/v1/assessments/current/answers/{item_id}",
        "The runner uses an issuance token. assessment_runner checks item revisions after sharing.",
    ),
    (
        "post",
        "/v1/assessments/current/submit",
        "The runner uses an issuance token. assessment_runner exercises submission and repeat submission.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/void",
        "Needs a finalized attempt. assessment_staff checks void and foreign submissions.",
    ),
    (
        "post",
        "/v1/me/calendar-connection/authorize",
        "needs a provider client; tests/calendar_connection.rs covers it",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add",
        "Needs a suggestion of a consenting pool candidate the pass does not hold: the operations pass covers foreign units, talent_rediscovery foreign suggestions.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/dismiss",
        "Needs a suggestion of a consenting pool candidate the pass does not hold: the operations pass covers foreign units, talent_rediscovery foreign suggestions.",
    ),
    (
        "post",
        "/v1/me/gate-proposals/{proposal_id}/confirm",
        "A proposal belongs to its own user; tests/gate_proposals.rs takes another organization's.",
    ),
    (
        "delete",
        "/v1/me/gate-proposals/{proposal_id}",
        "A proposal belongs to its own user; tests/gate_proposals.rs takes another organization's.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate",
        "Needs an AI-scoring consent the pass's candidate does not hold: the operations pass covers foreign IDs, fit_routes its write.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/interviews/{event_id}/cancel",
        "Needs a confirmed interview, whose cancel queues jobs the pass does not run: the operations pass covers foreign IDs, scheduling_booking_page.rs its writes.",
    ),
    (
        "post",
        "/v1/scheduling/current/book",
        "Public, scoped by the booking link alone: scheduling_booking_page.rs covers its tenant rows.",
    ),
    (
        "post",
        "/v1/scheduling/current/reschedule",
        "Public, scoped by the booking link alone: scheduling_booking_page.rs covers its tenant rows.",
    ),
    (
        "post",
        "/v1/scheduling/current/cancel",
        "Public, scoped by the booking link alone: scheduling_booking_page.rs covers its tenant rows.",
    ),
    (
        "post",
        "/v1/offers/current/accept",
        "Public, scoped by the offer link alone: the offers tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/offers/current/decline",
        "Public, scoped by the offer link alone: the offers tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/portal/application-confirmations",
        "Public, scoped by the link alone: the operations pass covers it, fast_apply_apply its writes.",
    ),
    (
        "post",
        "/v1/portal/application-submissions/{submission_id}/confirmation",
        "Scoped by an applicant session alone: the operations pass covers foreign IDs, fast_apply_confirmation its writes.",
    ),
    (
        "post",
        "/v1/compliance-exports",
        "Enterprise only: the Community build refuses before it reads, the Enterprise tests cover its isolation.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/recovery-code",
        "Needs a candidate with a phone: the operations pass covers foreign IDs, portal_codes its writes.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/phone-enrollment",
        "Needs a candidate with a phone: the operations pass covers foreign IDs, portal_phone_grant its writes.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-requests",
        "Records a request for a candidate: the operations pass covers foreign IDs, portal_phone_grant its writes.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/privacy-requests/{id}/identity-check",
        "Needs a request waiting in a phone session: the operations pass covers foreign IDs, portal_phone_grant its writes.",
    ),
    (
        "post",
        "/v1/portal/requests/{id}/confirm",
        "Needs a request waiting in a phone session and a link session: the operations pass covers foreign IDs, portal_phone_grant its writes.",
    ),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications",
        "Public and multipart: the fast_apply_apply and fast_apply_intake tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
        "Public and multipart: the talent_pool_intake tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/application-codes",
        "Public: the fast_apply_apply and identity_delivery tests cover its tenant rows.",
    ),
    (
        "get",
        "/v1/webhooks/messaging/whatsapp_cloud/{account_id}",
        "Public: the screening_whatsapp tests cover its handshake.",
    ),
    (
        "post",
        "/v1/webhooks/email/inbound/{adapter}",
        "Public and signed: the outreach notice tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/webhooks/messaging/whatsapp_cloud/{account_id}",
        "Public and signed: the screening_whatsapp tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/portal/codes",
        "Public and needs a code channel: the portal_codes and identity_issue tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/portal/codes/verify",
        "Public and needs a sent code: the identity_verify and portal_codes tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/portal/codes/recover",
        "Public and needs a sent recovery code: the portal_codes tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/portal/codes/select",
        "Public and needs a verified code: the identity_verify and portal_codes tests cover its tenant rows.",
    ),
    (
        "post",
        "/v1/privacy/application-submission-erasures",
        "No path ID, scoped by the session's organization: fast_apply_apply covers the write and the scope.",
    ),
    (
        "put",
        "/v1/privacy/code-channel",
        "Organization-level settings with no path ID: code_channel covers the write, tenancy the row-level security of organizations.",
    ),
    (
        "put",
        "/v1/privacy/confirmation-emails",
        "Organization-level setting with no path ID: fast_apply_apply covers the write, tenancy the row-level security of organizations.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents",
        "Takes a multipart file and object storage: the operations pass covers foreign IDs, resumes its write and another organization.",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document",
        "Needs a stored, eligible document: the operations pass covers foreign IDs, resumes its write and another organization.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses",
        "Needs a stored, eligible document: the operations pass covers foreign IDs, resumes its write and another organization.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/inbound-email",
        "Takes a raw message and object storage: the operations pass covers foreign IDs as the unit, inbound_email a foreign job and its writes.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review",
        "Needs a document waiting for review: the operations pass covers foreign IDs, inbound_email its writes.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download",
        "Writes one audit row for a document only a confirmation creates: fast_apply_apply covers it, the isolation pass its foreign IDs.",
    ),
    (
        "put",
        "/v1/privacy/code-channel/today",
        "Organization-level settings with no path ID: code_channel covers the write, tenancy the row-level security of identity_send_quota.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal",
        "Withdraws a consent for a candidate: the operations pass covers foreign IDs, recorded_withdrawal its write.",
    ),
    (
        "post",
        "/v1/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver",
        "Needs a finished delivery: the operations pass covers foreign IDs, webhooks its write.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/imports",
        "Takes a multipart file: the operations pass covers foreign units, the imports tests its write.",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/imports/{import_id}/mapping",
        "Needs an inspected import: the operations pass covers real foreign batches, the imports tests its write.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/imports/{import_id}/cancel",
        "Needs an uploaded file: the operations pass covers real foreign batches, the imports tests its write.",
    ),
    (
        "post",
        "/v1/business-units/{business_unit_id}/imports/{import_id}/commit",
        "Needs a previewed import: tests/import_commit.rs covers another organization and unit.",
    ),
];

/// The owner's passwords: at sign-up, after the change, and after the reset.
const PASSWORDS: [&str; 3] = [
    "a long switch password",
    "a long changed password",
    "a long reset password",
];

/// One owner of the pass and what its steps created.
struct Caller {
    /// The organization's index in the case.
    index: usize,
    /// The other caller's organization index in the case.
    peer_index: usize,
    owner: UserId,
    owner_email: String,
    /// The staff session the next staff step uses.
    token: String,
    unit: Option<String>,
    candidate: Option<String>,
    prospect: Option<String>,
    sequence: Option<String>,
    candidate_email: String,
    job: Option<String>,
    application: Option<String>,
    screening_session: Option<String>,
    applied: Option<String>,
    stage: Option<String>,
    assessment_template: Option<String>,
    assessment_submission: Option<String>,
    scorecard_template: Option<String>,
    scorecard_attribute: Option<String>,
    opening: Option<String>,
    /// The job's opening the PUT added.
    second_opening: Option<String>,
    /// The opening the next opening step acts on.
    target_opening: Option<String>,
    /// The job's pending approval, as the last submission returned it.
    approval: Option<String>,
    api_key: Option<String>,
    mcp_key: Option<String>,
    webhook: Option<String>,
    pool: Option<String>,
    account: Option<String>,
    /// The offer, and the revision and recipient tag its last submission returned.
    offer: Option<String>,
    offer_revision: i64,
    offer_recipient_tag: Option<String>,
    /// The career site revision the manual save made.
    revision: Option<String>,
    invitation: Option<String>,
    invitation_token: Option<String>,
    invited_email: String,
    invitee: Option<String>,
    invitee_email: String,
    reset_token: Option<String>,
    link_token: Option<String>,
    scheduling_link: Option<String>,
    recorded_interview: Option<String>,
    spam_cluster: Option<String>,
    portal_token: Option<String>,
    notice: Option<(u64, String)>,
    request: Option<String>,
    model: String,
    /// Every ID this owner's steps created or were given.
    created: BTreeSet<String>,
}

/// How a step's request authenticates.
enum Auth {
    Staff,
    Portal,
    Public,
}

/// One organization's expected name, slug and outreach cap.
type Settings = BTreeMap<String, (String, String, u64)>;

/// Every row of `table` as JSON, read in system scope.
async fn rows(pool: &PgPool, table: &str) -> Vec<Value> {
    ats_core::testing::snapshot(pool, table)
        .await
        .into_iter()
        .map(|row| serde_json::from_str(&row).unwrap())
        .collect()
}

/// The rows of `table` whose `column` is `value`, read in system scope.
async fn rows_where(pool: &PgPool, table: &str, column: &str, value: &str) -> Vec<Value> {
    rows(pool, table)
        .await
        .into_iter()
        .filter(|row| row[column].as_str() == Some(value))
        .collect()
}

/// The one row of `table` whose `column` is `value`.
async fn one_row(pool: &PgPool, table: &str, column: &str, value: &str, what: &str) -> Value {
    let found = rows_where(pool, table, column, value).await;
    assert_eq!(
        found.len(),
        1,
        "one {table} row with {column} {value} for {what}"
    );
    found.into_iter().next().unwrap()
}

/// Every organization's stored `(name, slug, outreach_daily_cap)`, by ID, read in system scope.
async fn stored_settings(pool: &PgPool) -> Settings {
    rows(pool, "organizations")
        .await
        .into_iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                (
                    row["name"].as_str().unwrap().to_owned(),
                    row["slug"].as_str().unwrap().to_owned(),
                    row["outreach_daily_cap"].as_u64().unwrap(),
                ),
            )
        })
        .collect()
}

/// The organizations of the rows of `table` whose `column` is `value`, read in system scope.
async fn stored_organizations(
    pool: &PgPool,
    table: &str,
    column: &str,
    value: &str,
) -> Vec<String> {
    rows_where(pool, table, column, value)
        .await
        .into_iter()
        .map(|row| row["organization_id"].as_str().unwrap().to_owned())
        .collect()
}

/// The backend PID and the tenant and system settings of the connection `pool` hands out, read
/// outside any transaction: acquiring a connection begins none, and a bare `SELECT` commits
/// none, so a scope a request left at session level is still visible here.
async fn connection_scope(pool: &PgPool) -> (i32, Option<String>, Option<String>) {
    let mut connection = pool.acquire().await.expect("acquire the pass's connection");
    sqlx::query_as(
        "SELECT pg_backend_pid(), \
                NULLIF(current_setting('talvoro.organization_id', true), ''), \
                NULLIF(current_setting('talvoro.system_access', true), '')",
    )
    .fetch_one(&mut *connection)
    .await
    .expect("read the connection scope")
}

/// Asserts the connection `pool` hands out is the backend `expected_pid` and neither setting
/// is set: a scope left at session level ends no transaction, and the next transaction setting
/// its own at transaction level would mask it from request outcomes alone.
async fn assert_connection_scope_neutral(pool: &PgPool, expected_pid: i32, what: &str) {
    let (pid, organization, system) = connection_scope(pool).await;
    assert_eq!(
        pid, expected_pid,
        "the single-connection pass stayed on one backend: {what}"
    );
    assert_eq!(
        organization, None,
        "no tenant scope is left on the connection: {what}"
    );
    assert_eq!(
        system, None,
        "no system scope is left on the connection: {what}"
    );
}

/// Asserts `stored` verifies `current` and no longer verifies `previous`: a fresh hash of the
/// old password (a new salt) differs from the old hash but still verifies the old password.
fn assert_password_is(stored: &str, current: &str, previous: &str, what: &str) {
    let passwords = Argon2Passwords::new();
    assert!(
        passwords.verify(current, Some(stored)).matched,
        "the stored hash verifies the new password: {what}"
    );
    assert!(
        !passwords.verify(previous, Some(stored)).matched,
        "the stored hash no longer verifies the previous password: {what}"
    );
}

/// The messages recorded from index `since` on: the ones a step produced, never earlier ones
/// (candidate creation already mailed the same address and path as a portal link request).
fn new_messages(email: &RecordingEmailSender, since: usize) -> Vec<RecordedEmail> {
    let sent = email.sent();
    assert!(sent.len() >= since, "the mailbox only grows");
    sent[since..].to_vec()
}

/// The SHA-256 of `token` as lowercase hex, as a snapshot stores a bytea column.
fn token_hash_hex(token: &str, what: &str) -> String {
    let parsed = LinkToken::parse(token).unwrap_or_else(|| panic!("a link token for {what}"));
    parsed
        .hash()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether `row` stores `token` in `column` (a bytea shown as `\x…` hex by a snapshot).
fn stores_token(row: &Value, column: &str, token: &str, what: &str) -> bool {
    row[column]
        .as_str()
        .unwrap_or_default()
        .trim_start_matches("\\x")
        == token_hash_hex(token, what)
}

/// Asserts `messages` is exactly one new message to `to` naming `organization`, and returns
/// its link token for `path`.
fn new_mail_token(
    messages: &[RecordedEmail],
    to: &str,
    organization: &str,
    path: &str,
    what: &str,
) -> String {
    assert_eq!(
        messages.len(),
        1,
        "exactly one new message for {what}: {} new",
        messages.len()
    );
    let message = &messages[0];
    assert_eq!(message.email.to().len(), 1, "one recipient for {what}");
    assert_eq!(
        message.email.to()[0].address(),
        to,
        "the new message goes to the expected recipient for {what}"
    );
    assert!(
        message.email.text_body().contains(organization),
        "the new message names the caller's organization for {what}"
    );
    common::team::link_token(message.email.text_body(), path)
}

/// One app the pass sends through: a pool, its router, and the shared background tasks. The
/// shared-pool pass clones the case's app; the single-connection pass builds its router on a
/// pool of one physical connection to the same database.
struct SwitchApp {
    pool: PgPool,
    router: Router,
    background: BackgroundTasks,
    /// The backend of the pass's one physical connection, recorded when the pool is built;
    /// `None` on the shared pool, whose connections are not one backend.
    backend_pid: Option<i32>,
}

impl SwitchApp {
    fn from_auth(app: &AuthApp) -> Self {
        Self {
            pool: app.pool.clone(),
            router: app.router.clone(),
            background: app.background.clone(),
            backend_pid: None,
        }
    }

    async fn single_connection(app: &AuthApp) -> Self {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(app.test_db.connect_options())
            .await
            .expect("connect on one physical connection");
        let backend_pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
            .fetch_one(&pool)
            .await
            .expect("record the single connection's backend");
        let mut state = ats_api::app::AppState::new(pool.clone(), ats_core::testing::digest_keys())
            .with_clock(app.clock.clone())
            .with_passwords(app.passwords.clone())
            .with_auth(ats_api::app::AuthConfig {
                public_origin: Some(common::ORIGIN.to_owned()),
                sessions: ats_core::auth::SessionSettings::default(),
                trusted_proxies: Vec::new(),
            })
            .with_llm_gateway(common::default_test_gateway(&pool, app.clock.clone()));
        state.email = app.email.clone();
        state.background = app.background.clone();
        state.secrets = Some(common::test_secret_keys());
        state.screening_hash_key = Some(ats_core::testing::screening_hash_key());
        state.screening = Some(common::screening_config());
        state.assessment_link_key = Some(
            ats_core::assessments::credential::AssessmentLinkKey::parse(
                ats_core::testing::TEST_OFFER_LINK_KEY,
            )
            .unwrap(),
        );
        let router = ats_api::app::router(state, ats_api::app::LayerConfig::default());
        Self {
            pool,
            router,
            background: app.background.clone(),
            backend_pid: Some(backend_pid),
        }
    }
}

/// The AI audit state of one organization: entry count, head sequence, and head hash as hex.
async fn audit_state(pool: &PgPool, organization: &str) -> (u64, i64, String) {
    let entries = rows_where(
        pool,
        "ai_scoring_audit_logs",
        "organization_id",
        organization,
    )
    .await
    .len() as u64;
    let heads = rows_where(
        pool,
        "ai_audit_chain_heads",
        "organization_id",
        organization,
    )
    .await;
    match heads.first() {
        Some(head) => (
            entries,
            head["chain_seq"].as_i64().unwrap_or_default(),
            head["row_hash"]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches("\\x")
                .to_owned(),
        ),
        None => (entries, 0, "0".repeat(64)),
    }
}

/// Gives the two organizations of `pair` distinct AI audit counts and heads: both are brought
/// past the larger of their counts, the first to one past it and the second to two past it, by
/// scoring a candidate of each with the fake AI feature under a granted consent. Returns the
/// extra IDs each organization gained, by the organization's index in `tenants`.
async fn seed_audit_heads(
    app: &AuthApp,
    tenants: &[Tenant],
    pair: [usize; 2],
    n: u32,
) -> BTreeMap<usize, BTreeSet<String>> {
    let mut counts = Vec::new();
    for index in pair {
        counts.push(
            rows_where(
                &app.pool,
                "ai_scoring_audit_logs",
                "organization_id",
                &tenants[index].id.to_string(),
            )
            .await
            .len() as u64,
        );
    }
    let base = counts.iter().copied().max().unwrap_or_default();
    let mut seeded: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for (position, &index) in pair.iter().enumerate() {
        let tenant = &tenants[index];
        let needed = base + 1 + position as u64 - counts[position];
        assert!(needed >= 1, "the audit seed adds entries for {index}");
        let mut created = BTreeSet::new();
        let (unit, candidate) = match tenant.candidates.first() {
            Some(candidate) => (candidate.unit, candidate.id),
            None => {
                let unit = tenant.units[0].id;
                let candidate = ats_core::testing::insert_candidate(
                    &app.pool,
                    tenant.id,
                    unit,
                    tenant.users[0].id,
                    "Switch Audit Candidate",
                    &format!("switch-audit-{n}-{index}@example.com"),
                    common::start_time(),
                )
                .await;
                created.insert(candidate.to_string());
                (unit, candidate)
            }
        };
        let granted_at = ats_core::ai::Clock::now(app.clock.as_ref())
            .checked_sub(jiff::SignedDuration::from_hours(1))
            .unwrap();
        ats_core::testing::ai_feature::append_consent(
            &app.pool,
            tenant.id,
            unit,
            candidate,
            ats_core::country_packs::Purpose::AiScoring,
            ats_core::privacy::consents::ConsentAction::Granted,
            1,
            None,
            granted_at,
        )
        .await;
        let fake = Arc::new(ats_core::ai::FakeProvider::new());
        let feature = ats_core::testing::ai_feature::ScoringFeature::new(
            app.pool.clone(),
            ats_core::testing::ai_feature::fake_gateway(fake, app.clock.clone()),
            app.clock.clone(),
        );
        for _ in 0..needed {
            let scored = feature
                .score(
                    tenant.id,
                    unit,
                    candidate,
                    ats_core::privacy::audit::Actor::System,
                )
                .await
                .expect("score the audit seed candidate");
            match scored {
                ats_core::testing::ai_feature::ScoreOutcome::Stored(id) => {
                    created.insert(id.to_string());
                }
                other => panic!("the audit seed was not stored: {other:?}"),
            }
        }
        seeded.insert(index, created);
    }
    seeded
}

impl Caller {
    /// The unit the caller's steps created.
    fn unit(&self) -> String {
        Self::id(&self.unit, "unit")
    }

    fn id(value: &Option<String>, what: &str) -> String {
        value
            .clone()
            .unwrap_or_else(|| panic!("no {what} from an earlier step"))
    }

    /// `path` with its parameters filled in.
    fn uri(&self, path: &str) -> String {
        let mut uri = path.to_owned();
        let values = [
            ("{business_unit_id}", &self.unit, "unit"),
            ("{candidate_id}", &self.candidate, "candidate"),
            ("{prospect_id}", &self.prospect, "prospect"),
            ("{sequence_id}", &self.sequence, "sequence"),
            (
                "{template_id}",
                &self.assessment_template,
                "assessment template",
            ),
            (
                "{submission_id}",
                &self.assessment_submission,
                "assessment submission",
            ),
            ("{job_id}", &self.job, "job"),
            ("{application_id}", &self.application, "application"),
            ("{stage_id}", &self.stage, "stage"),
            ("{opening_id}", &self.target_opening, "target opening"),
            ("{offer_id}", &self.offer, "offer"),
            ("{revision_id}", &self.revision, "revision"),
            ("{api_key_id}", &self.api_key, "API key"),
            ("{mcp_key_id}", &self.mcp_key, "MCP key"),
            ("{endpoint_id}", &self.webhook, "webhook endpoint"),
            ("{pool_id}", &self.pool, "interviewer pool"),
            ("{link_id}", &self.scheduling_link, "scheduling link"),
            (
                "{interview_id}",
                &self.recorded_interview,
                "recorded interview",
            ),
            ("{cluster_id}", &self.spam_cluster, "spam cluster"),
            ("{account_id}", &self.account, "messaging account"),
            ("{session_id}", &self.screening_session, "screening session"),
            ("{invitation_id}", &self.invitation, "invitation"),
            ("{user_id}", &self.invitee, "invitee"),
            ("{id}", &self.request, "privacy request"),
        ];
        for (parameter, value, what) in values {
            if uri.contains(parameter) {
                uri = uri.replace(parameter, &Self::id(value, what));
            }
        }
        uri.replace("{purpose}", "ai_scoring")
    }
}

/// Runs the tenant switches of one case twice over the case's organizations: first on one
/// physical connection with the owners of `pair` in reverse order, then on the shared pool in
/// the given order. Each pass creates fresh switch fixtures (owners, units, candidates) in the
/// case's organizations; creating the organizations themselves again would double the case's
/// fixture cost for no new coverage. The second pass uses an offset case number so its fixture
/// addresses and model names cannot collide with the first pass's rows.
pub async fn run_tenant_switches(
    app: &AuthApp,
    digest: &TenantDigest,
    email: &RecordingEmailSender,
    tenants: &[Tenant],
    pair: [usize; 2],
    n: u32,
) {
    let hash = hash_with_params(PASSWORDS[0], MEMORY_KIB, ITERATIONS, PARALLELISM);
    let seeded = seed_audit_heads(app, tenants, pair, n).await;
    let single = SwitchApp::single_connection(app).await;
    let first_pass = run_switch_pass(
        &single,
        &hash,
        digest,
        email,
        tenants,
        [pair[1], pair[0]],
        n,
        &seeded,
        &BTreeMap::new(),
        "single-connection pass",
    )
    .await;
    single.pool.close().await;
    // Every fixture and response-subrecord ID the first pass created for a caller stays
    // foreign to the other caller in the second pass, by organization index.
    assert!(
        first_pass.values().all(|created| !created.is_empty()),
        "the single-connection pass created IDs to carry over for each caller"
    );
    let first_pass_created = first_pass;
    let shared = SwitchApp::from_auth(app);
    run_switch_pass(
        &shared,
        &hash,
        digest,
        email,
        tenants,
        pair,
        n.wrapping_add(1_000_003),
        &seeded,
        &first_pass_created,
        "shared-pool pass",
    )
    .await;
}

/// One tenant-switch pass: the owners of `pair`, in that order, take every step in turn on
/// `app`, on fresh switch fixtures. `seeded` holds the audit-seed IDs by organization index,
/// and `carried` holds the IDs an earlier pass created, by organization index: a caller's
/// peer's carried IDs are foreign to every step of this pass.
/// Returns every caller's created IDs by its organization index, for the next pass to carry.
#[allow(clippy::too_many_arguments)]
async fn run_switch_pass(
    app: &SwitchApp,
    hash: &str,
    digest: &TenantDigest,
    email: &RecordingEmailSender,
    tenants: &[Tenant],
    pair: [usize; 2],
    n: u32,
    seeded: &BTreeMap<usize, BTreeSet<String>>,
    carried: &BTreeMap<usize, BTreeSet<String>>,
    label: &str,
) -> BTreeMap<usize, BTreeSet<String>> {
    let mut callers = Vec::new();
    for (position, index) in pair.iter().enumerate() {
        let index = *index;
        let peer_index = pair[1 - position];
        let tenant = &tenants[index];
        let owner_email = format!("switch-{n}-{index}@example.com");
        let owner = ats_core::testing::insert_user(
            &app.pool,
            tenant.id,
            &owner_email,
            ats_core::auth::OrgRole::Owner,
            Some(hash),
        )
        .await;
        let token = common::session_for(&app.pool, tenant.id, owner).await;
        let mut created = BTreeSet::from([owner.to_string()]);
        if let Some(extra) = seeded.get(&index) {
            created.extend(extra.iter().cloned());
        }
        callers.push(Caller {
            index,
            peer_index,
            owner,
            owner_email,
            token,
            unit: None,
            candidate: None,
            prospect: None,
            sequence: None,
            candidate_email: format!("switch-candidate-{n}-{index}@example.com"),
            job: None,
            application: None,
            screening_session: None,
            applied: None,
            stage: None,
            assessment_template: None,
            assessment_submission: None,
            scorecard_template: None,
            scorecard_attribute: None,
            opening: None,
            second_opening: None,
            target_opening: None,
            approval: None,
            api_key: None,
            mcp_key: None,
            webhook: None,
            pool: None,
            account: None,
            offer: None,
            offer_revision: 0,
            offer_recipient_tag: None,
            revision: None,
            invitation: None,
            invitation_token: None,
            invited_email: format!("switch-invited-{n}-{index}@example.com"),
            invitee: None,
            invitee_email: format!("switch-invitee-{n}-{index}@example.com"),
            reset_token: None,
            link_token: None,
            scheduling_link: None,
            recorded_interview: None,
            spam_cluster: None,
            portal_token: None,
            notice: None,
            request: None,
            model: format!("switch-model-{n}-{index}"),
            created,
        });
    }
    // Each caller has a calendar connection, so that a disconnect has a row of its own to
    // remove and another organization's row beside it, which the digest watches.
    for caller in &callers {
        connect_calendar(&app.pool, &tenants[caller.index], caller.owner).await;
    }
    // The names the main pass left (it renames the caller's organization).
    let mut settings = stored_settings(&app.pool).await;
    let mut before = digest.read(&app.pool).await;
    if let Some(backend_pid) = app.backend_pid {
        assert_connection_scope_neutral(
            &app.pool,
            backend_pid,
            &format!("{label} before the pass"),
        )
        .await;
    }
    let mut switches = 0;
    for (step, &(method, path)) in SWITCH_STEPS.iter().enumerate() {
        for turn in 0..callers.len() {
            let (own_callers, other_callers) = callers.split_at_mut(turn);
            let (caller, rest) = other_callers.split_first_mut().unwrap();
            let mut other_created: BTreeSet<String> = own_callers
                .iter()
                .chain(rest.iter())
                .flat_map(|other| other.created.iter().cloned())
                .collect();
            if let Some(peer_carried) = carried.get(&caller.peer_index) {
                other_created.extend(peer_carried.iter().cloned());
            }
            let after = switch(
                app,
                email,
                tenants,
                caller,
                &mut settings,
                (step, method, path),
                &other_created,
                n,
                label,
            )
            .await;
            let after_digest = digest.read(&app.pool).await;
            let what = format!(
                "{label} switch step {step}: {} {path} as an owner of organization {}",
                method.to_uppercase(),
                tenants[caller.index].id
            );
            assert_others_unchanged(&before, &after_digest, &tenants[caller.index], &what);
            if path == PREVIEW_SEQUENCE {
                assert_eq!(after_digest, before, "preview changed a row: {what}");
            }
            assert_eq!(after, settings, "stored organization settings: {what}");
            before = after_digest;
            switches += 1;
        }
    }
    assert_eq!(switches, 2 * SWITCH_STEPS.len(), "{label}");
    if let Some(backend_pid) = app.backend_pid {
        assert_connection_scope_neutral(&app.pool, backend_pid, &format!("{label} after the pass"))
            .await;
    }
    callers
        .iter()
        .map(|caller| (caller.index, caller.created.clone()))
        .collect()
}

const ASSESSMENTS: &str =
    "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments";
const IMPORT_PROFILE: &str = "/v1/business-units/{business_unit_id}/crm/import-profile";
const UPDATE_PROFILE: &str =
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile";
const ADD_PROSPECT: &str = "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects";
const CREATE_SEQUENCE: &str =
    "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences";
const EDIT_SEQUENCE: &str =
    "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}";
const PREVIEW_SEQUENCE: &str =
    "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/preview";
const ACTIVATE_SEQUENCE: &str =
    "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/activate";
const ARCHIVE_SEQUENCE: &str =
    "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/archive";
const DISMISS_PROSPECT: &str =
    "/v1/business-units/{business_unit_id}/prospects/{prospect_id}/dismiss";
const SCHEDULING_LINKS: &str =
    "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links";
const COPILOT: &str = "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/copilot";
const SPEAKERS: &str =
    "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/speakers";
const RECORDED_INTERVIEW: &str =
    "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}";
const REVIEW_SPAM: &str = "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}/review";

async fn connect_calendar(pool: &PgPool, tenant: &Tenant, user: UserId) {
    ats_core::testing::system_execute(
        pool,
        &format!(
            "INSERT INTO calendar_connections
                 (id, organization_id, user_id, provider, provider_account_id, refresh_token,
                  granted_scopes, status, revision, token_version, created_at, updated_at)
             VALUES (gen_random_uuid(), '{}', '{user}', 'google', '{user}', '\\x00', '{{}}',
                  'active', 1, 1, now(), now())",
            tenant.id.as_uuid(),
        ),
    )
    .await;
}

/// One step of one owner: sends its request, checks the answer and the stored rows, and
/// records what it created. Returns every organization's stored name and slug afterwards.
#[allow(clippy::too_many_arguments)]
async fn switch(
    app: &SwitchApp,
    email: &RecordingEmailSender,
    tenants: &[Tenant],
    caller: &mut Caller,
    settings: &mut Settings,
    (step, method, path): (usize, &str, &str),
    other_created: &BTreeSet<String>,
    n: u32,
    label: &str,
) -> Settings {
    let own = &tenants[caller.index];
    let own_id = own.id.to_string();
    let slug = settings[&own_id].1.clone();
    // A link needs a connected calendar, and an earlier step disconnected the caller's.
    if (method, path) == ("post", SCHEDULING_LINKS) {
        connect_calendar(&app.pool, own, caller.owner).await;
    }
    let (auth, body, status): (Auth, Option<Value>, u16) = match (method, path) {
        ("post", ASSESSMENTS) => (
            Auth::Staff,
            Some(
                json!({"template_id": Caller::id(&caller.assessment_template, "assessment template")}),
            ),
            201,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/resend",
        ) => (Auth::Staff, Some(json!({})), 200),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/share"
            | "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/cancel",
        ) => (Auth::Staff, None, 200),
        ("post", IMPORT_PROFILE) => (
            Auth::Staff,
            Some(json!({
                "job_id": Caller::id(&caller.job, "job"),
                "full_name": "Imported Prospect",
                "email": format!("switch-sourcing-{n}-{}@example.com", caller.index),
            })),
            201,
        ),
        ("put", UPDATE_PROFILE) => (Auth::Staff, Some(json!({"headline":"Engineer"})), 200),
        ("post", ADD_PROSPECT) => (
            Auth::Staff,
            Some(json!({"candidate_id":Caller::id(&caller.candidate,"candidate")})),
            201,
        ),
        ("post", CREATE_SEQUENCE) => (
            Auth::Staff,
            Some(json!({
                "name":"Introduction", "locale":"en-US",
                "steps":[{"channel":"email","subject":"Hello {first_name}","body":"An opening for {job_title}","wait_days":0}]
            })),
            201,
        ),
        ("patch", EDIT_SEQUENCE) => (
            Auth::Staff,
            Some(json!({"name":"Updated introduction"})),
            200,
        ),
        ("post", PREVIEW_SEQUENCE) => (
            Auth::Staff,
            Some(json!({"prospect_id": Caller::id(&caller.prospect, "prospect")})),
            200,
        ),
        ("post", ACTIVATE_SEQUENCE | ARCHIVE_SEQUENCE | DISMISS_PROSPECT) => {
            (Auth::Staff, None, 200)
        }
        ("post", COPILOT) => (Auth::Staff, None, 201),
        ("put", SPEAKERS) => (
            Auth::Staff,
            Some(json!({"roles":[{"label":"Alex","role":"candidate"}]})),
            200,
        ),
        ("delete", RECORDED_INTERVIEW) => (Auth::Staff, None, 204),
        ("post", REVIEW_SPAM) => {
            let application = Caller::id(&caller.application, "application")
                .parse()
                .unwrap();
            let cluster = common::insert_spam_cluster(&app.pool, own.id, &[application]).await;
            caller.created.insert(cluster.to_string());
            caller.spam_cluster = Some(cluster.to_string());
            (
                Auth::Staff,
                Some(json!({"decision":"dismiss", "revision":1, "reject":[]})),
                200,
            )
        }
        ("post", SCHEDULING_LINKS) => (
            Auth::Staff,
            Some(json!({
                "interviewer_user_id": caller.owner.as_uuid(),
                "title": "Switch interview",
                "duration_minutes": 45,
            })),
            201,
        ),
        ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend") => {
            (Auth::Staff, Some(json!({})), 200)
        }
        ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share")
        | ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel") => {
            (Auth::Staff, None, 200)
        }
        ("get", "/v1/organization") | ("get", "/v1/me") => (Auth::Staff, None, 200),
        ("patch", "/v1/organization") => {
            let name = format!("Switched {n} {}", caller.index);
            let cap = (caller.index % 200 + 1) as u64;
            let settings = settings.get_mut(&own_id).unwrap();
            settings.0 = name.clone();
            settings.2 = cap;
            (
                Auth::Staff,
                Some(json!({ "name": name, "outreach_daily_cap": cap })),
                200,
            )
        }
        ("put", "/v1/me/scheduling-preferences") => (
            Auth::Staff,
            Some(json!({
                "time_zone": "Etc/UTC",
                "weekly_hours": { "mon": [{ "start": "09:00", "end": "17:00" }] },
                "daily_cap": caller.index % 20 + 1,
            })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/interviewer-pools") => (
            Auth::Staff,
            Some(json!({
                "name": format!("Switch {n} {}", caller.index),
                "allocation": "round_robin",
                "member_user_ids": [caller.owner],
            })),
            201,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}") => (
            Auth::Staff,
            Some(json!({ "allocation": "least_busy" })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive") => {
            (Auth::Staff, None, 200)
        }
        ("post", "/v1/webhook-endpoints") => (
            Auth::Staff,
            Some(json!({
                "url": "https://hooks.example.com/switch",
                "events": ["job.approval_requested"],
            })),
            201,
        ),
        ("patch", "/v1/webhook-endpoints/{endpoint_id}") => {
            (Auth::Staff, Some(json!({ "description": "Switched" })), 200)
        }
        ("post", "/v1/webhook-endpoints/{endpoint_id}/rotate-secret") => (Auth::Staff, None, 200),
        ("post", "/v1/webhook-endpoints/{endpoint_id}/test") => (Auth::Staff, None, 202),
        ("delete", "/v1/webhook-endpoints/{endpoint_id}") => (Auth::Staff, None, 204),
        ("post", "/v1/business-units") => (
            Auth::Staff,
            Some(json!({ "name": format!("Switch {n} {}", caller.index), "country_code": "US" })),
            201,
        ),
        ("patch", "/v1/business-units/{business_unit_id}") => (
            Auth::Staff,
            Some(json!({ "name": format!("Switched unit {n} {}", caller.index) })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/lookup") => (
            Auth::Staff,
            Some(json!({ "key": "nobody@example.test" })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/search") => (
            Auth::Staff,
            Some(json!({ "semantic_text": "engineer", "filter": {} })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/natural-search") => {
            (Auth::Staff, Some(json!({ "query": "engineer" })), 200)
        }
        ("post", "/v1/business-units/{business_unit_id}/archive")
        | ("post", "/v1/business-units/{business_unit_id}/unarchive")
        | ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export")
        | ("post", "/v1/messaging/accounts/{account_id}/disable")
        | ("post", "/v1/invitations/{invitation_id}/resend")
        | ("post", "/v1/users/{user_id}/deactivate")
        | ("post", "/v1/users/{user_id}/reactivate")
        | ("post", "/v1/ai-audit-logs/verify") => (Auth::Staff, None, 200),
        ("get", "/v1/me/mcp-keys") | ("get", "/v1/mcp-keys") => (Auth::Staff, None, 200),
        ("post", "/v1/me/mcp-keys") => (
            Auth::Staff,
            Some(json!({
                "name": "Tenant switch agent",
                "current_password": PASSWORDS[0],
                // Thirty days after the test clock's start.
                "expires_at": "2026-12-30T10:00:00Z",
            })),
            201,
        ),
        ("post", "/mcp") => (
            Auth::Staff,
            Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })),
            200,
        ),
        ("delete", "/v1/me/mcp-keys/{mcp_key_id}")
        | ("delete", "/v1/mcp-keys/{mcp_key_id}")
        | ("delete", "/v1/api-keys/{api_key_id}")
        | ("delete", "/v1/invitations/{invitation_id}")
        | ("delete", "/v1/llm-credentials")
        | ("delete", "/v1/me/calendar-connection")
        | ("delete", "/v1/users/{user_id}/calendar-connection")
        | ("delete", "/v1/auth/sessions/current") => (Auth::Staff, None, 204),
        ("post", "/v1/business-units/{business_unit_id}/candidates") => (
            Auth::Staff,
            Some(json!({
                "full_name": "Switch Candidate",
                "email": caller.candidate_email,
                "country_code": "US",
            })),
            201,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}") => (
            Auth::Staff,
            Some(if caller.screening_session.is_some() {
                json!({ "email": format!("corrected-{}", caller.candidate_email) })
            } else {
                json!({ "full_name": "Switched Candidate" })
            }),
            200,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
        ) => (
            Auth::Staff,
            Some(json!({ "received_via": "letter", "given_on": "2026-11-30" })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs") => (
            Auth::Staff,
            Some(json!({ "title": "Switch job", "location_country_code": "US" })),
            201,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/career-site") => (
            Auth::Staff,
            Some(json!({ "career_site_slug": format!("switch-{n}-{}", caller.index) })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/career-site/revisions") => (
            Auth::Staff,
            Some(json!({ "language": "en-US", "document": {
                "version": 1,
                "theme": { "theme_mode": "light", "brand_primary_color": "#1F6FEB",
                    "font_pair": "veytor", "logo_url": null },
                "blocks": [
                    { "type": "hero", "headline": "Switch site", "subheadline": "",
                        "cta_label": "Roles" },
                    { "type": "open_roles_board", "title": "Roles",
                        "filters": { "country": true, "department": true } },
                ],
            } })),
            201,
        ),
        ("post", "/v1/business-units/{business_unit_id}/career-site/revisions/generate") => (
            Auth::Staff,
            Some(
                json!({ "language": "en-US", "prompt": "Refine this switched site",
                "parent_revision_id": Caller::id(&caller.revision, "revision") }),
            ),
            201,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish",
        ) => (
            Auth::Staff,
            Some(json!({ "expected_published_revision_id": null })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => (
            Auth::Staff,
            Some(json!({"candidate_id": Caller::id(&caller.candidate, "candidate")})),
            201,
        ),
        ("post", "/v1/business-units/{business_unit_id}/applications/{application_id}/offers")
        | ("patch", "/v1/business-units/{business_unit_id}/offers/{offer_id}") => (
            Auth::Staff,
            Some(json!({
                "job_opening_id": Caller::id(&caller.opening, "opening"),
                "start_date": "2099-01-05",
                "base_salary_cents": 12_000_000,
                "approver_user_ids": [caller.owner],
            })),
            if method == "post" { 201 } else { 200 },
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit")
        | ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/recall")
        | ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/reopen")
        | ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/withdraw") => {
            (Auth::Staff, None, 200)
        }
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/send")
        | ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend")
        | ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/share") => {
            (Auth::Staff, Some(json!({})), 200)
        }
        // The owner approves their own submission, which only an owner may.
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve") => (
            Auth::Staff,
            Some(json!({
                "revision": caller.offer_revision,
                "recipient_tag": Caller::id(&caller.offer_recipient_tag, "recipient tag"),
            })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/reject") => (
            Auth::Staff,
            Some(json!({ "revision": caller.offer_revision, "comment": "Not yet." })),
            200,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
        ) => (Auth::Staff, Some(json!({ "channel": "email" })), 201),
        (
            "post",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel",
        ) => (Auth::Staff, None, 200),
        (
            "post",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient",
        ) => (Auth::Staff, Some(json!({ "confirmation": true })), 200),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages") => {
            (Auth::Staff, Some(json!({"name":"Switch review"})), 201)
        }
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}") => {
            (Auth::Staff, Some(json!({"name":"Switched review"})), 200)
        }
        (
            "put",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
        ) => (
            Auth::Staff,
            Some(json!({"attributes":[{"name":"Switch communication"}]})),
            200,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
        ) => (Auth::Staff, Some(json!({"user_ids":[caller.owner]})), 200),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
        ) => (
            Auth::Staff,
            Some(
                json!({"ratings":[{"attribute_id":Caller::id(&caller.scorecard_attribute, "scorecard attribute"),"rating":"yes"}],
                "recommendation":"yes","notes":"Switch scorecard"}),
            ),
            201,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
        ) => (
            Auth::Staff,
            Some(json!({
                "from_stage_id": Caller::id(&caller.applied, "applied stage"),
                "to_stage_id": Caller::id(&caller.stage, "stage"),
                "expected_revision": 0,
            })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage") => {
            (
                Auth::Staff,
                Some(json!({
                    "to_stage_id": Caller::id(&caller.applied, "applied stage"),
                    "items": [{"application_id": Caller::id(&caller.application, "application"),
                               "from_stage_id": Caller::id(&caller.stage, "stage"),
                               "expected_revision": 1}],
                })),
                200,
            )
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive",
        ) => (Auth::Staff, None, 200),
        // The content a job needs to be submitted: the unit is a US unit, so a state without a
        // pay transparency law keeps the pay range optional.
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}") => (
            Auth::Staff,
            Some(json!({
                "title": "Switched job",
                "description": "Build and run the services.",
                "contract_type": "full_time",
                "location_subdivision_code": "US-TX",
                "requirements_json": { "criteria": [
                    { "name": "Rust", "description": "Production services.", "weight": 100, "must_have": true }
                ] },
            })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/assessment-templates") => (
            Auth::Staff,
            Some(json!({"kind": "disc", "title": format!("Profile {}", caller.index)})),
            201,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}") => (
            Auth::Staff,
            Some(json!({"title": format!("Updated profile {}", caller.index)})),
            200,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive",
        ) => (Auth::Staff, None, 200),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile") => (
            Auth::Staff,
            Some(json!({"d": 1, "i": caller.index, "s": 0, "c": 0})),
            200,
        ),
        ("delete", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile") => {
            (Auth::Staff, None, 204)
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through") => (
            Auth::Staff,
            Some(json!({ "valid_through": format!("2030-01-{:02}T00:00:00Z", n % 28 + 1) })),
            200,
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings") => (
            Auth::Staff,
            Some(json!([{ "id": Caller::id(&caller.opening, "opening") }, {}])),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect") => (
            Auth::Staff,
            Some(json!({ "brief": "Draft this switched job" })),
            200,
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions") => (
            Auth::Staff,
            Some(json!({ "questions": [{
                "text": format!("Switch question {n} {}?", caller.index),
                "criteria": [{ "text": "Gives a reason" }],
            }] })),
            200,
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings") => (
            Auth::Staff,
            Some(json!({
                "weights": { "overall_skill": 50, "recent_skill": 30, "seniority": 20 },
                "recency_window_months": 24, "seniority_level": null,
            })),
            200,
        ),
        ("post", "/v1/messaging/accounts") => (
            Auth::Staff,
            Some(json!({
                "kind": "whatsapp",
                "display_name": format!("Switch account {n} {}", caller.index),
                "sender_id": format!("1{n:06}{}", caller.index),
                "provider_account_id": format!("2{n:06}{}", caller.index),
                "access_secret": format!("switch-token-{n}-{}", caller.index),
                "webhook_secret": format!("switch-secret-{n}-{}", caller.index),
            })),
            201,
        ),
        ("patch", "/v1/messaging/accounts/{account_id}") => (
            Auth::Staff,
            Some(json!({ "display_name": format!("Switched account {n} {}", caller.index) })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit")
        | ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw")
        | ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish")
        | ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/close")
        | (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill",
        )
        | (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel",
        )
        | (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen",
        ) => (Auth::Staff, None, 200),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve") => (
            Auth::Staff,
            Some(
                json!({ "approval_id": Caller::id(&caller.approval, "approval"), "comment": "Looks right." }),
            ),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject") => (
            Auth::Staff,
            Some(
                json!({ "approval_id": Caller::id(&caller.approval, "approval"), "comment": "Not yet." }),
            ),
            200,
        ),
        ("post", "/v1/invitations") => (
            Auth::Staff,
            Some(json!({
                "email": caller.invited_email,
                "org_role": "member",
                "memberships": [{ "business_unit_id": caller.unit(), "role": "recruiter" }],
            })),
            201,
        ),
        ("post", "/v1/invitations/lookup") => {
            // An invitation the invitation API issued to the caller's organization, mailed to
            // the invitee: the lookup and the acceptance use the token that mail carried.
            let mail_before_create = email.sent().len();
            let create = common::send(
                &app.router,
                common::session_request(
                    "POST",
                    "/v1/invitations",
                    Some(&caller.token),
                    Some(&json!({
                        "email": caller.invitee_email,
                        "org_role": "member",
                        "memberships": [{
                            "business_unit_id": own.units[0].id.to_string(),
                            "role": "recruiter",
                        }],
                    })),
                ),
            )
            .await;
            assert_eq!(
                create.status, 201,
                "the API-issued lookup invitation: {} {}",
                create.status, create.text
            );
            let invitation = create.json()["id"]
                .as_str()
                .expect("a lookup invitation ID")
                .to_owned();
            caller.created.insert(invitation.clone());
            caller.invitation = Some(invitation);
            app.background.idle().await;
            let token = new_mail_token(
                &new_messages(email, mail_before_create),
                &caller.invitee_email,
                &settings[&own_id].0.clone(),
                ats_core::auth::invitations::ACCEPT_PATH,
                &format!("{label} the invitation mailed for the lookup"),
            );
            caller.invitation_token = Some(token.clone());
            (Auth::Public, Some(json!({ "token": token })), 200)
        }
        ("post", "/v1/invitations/accept") => (
            Auth::Public,
            Some(json!({
                "token": Caller::id(&caller.invitation_token, "invitation token"),
                "display_name": "Switch Invitee",
                "password": "a long invitee password",
            })),
            200,
        ),
        ("patch", "/v1/users/{user_id}") => (
            Auth::Staff,
            Some(json!({ "display_name": "Switched Invitee" })),
            200,
        ),
        ("put", "/v1/users/{user_id}/memberships") => (
            Auth::Staff,
            Some(json!([{ "business_unit_id": caller.unit(), "role": "recruiter" }])),
            200,
        ),
        ("post", "/v1/api-keys") => (
            Auth::Staff,
            Some(json!({
                "name": "Tenant switch key",
                "grant": { "role": "recruiter", "business_unit_id": caller.unit() }
            })),
            201,
        ),
        ("put", "/v1/llm-credentials") => (
            Auth::Staff,
            Some(json!({
                "provider": "anthropic",
                "model": caller.model,
                "api_key": format!("sk-switch-{n}"),
            })),
            200,
        ),
        ("put", "/v1/sso/oidc") => (
            Auth::Staff,
            Some(json!({
                "issuer": format!("https://{slug}.example.com/"),
                "client_id": own_id,
                "client_secret": "test-secret",
                "allowed_email_domains": ["example.com"],
                "enabled": true,
            })),
            403,
        ),
        ("delete", "/v1/sso/oidc") => (Auth::Staff, None, 403),
        ("post", "/v1/auth/sso/start") => (
            Auth::Public,
            Some(json!({ "organization_slug": slug, "email": caller.owner_email })),
            403,
        ),
        ("post", "/v1/portal/links") => (
            Auth::Public,
            Some(json!({ "organization_slug": slug, "email": caller.candidate_email })),
            202,
        ),
        ("post", "/v1/portal/sessions") => (
            Auth::Public,
            Some(json!({ "token": Caller::id(&caller.link_token, "portal link token") })),
            200,
        ),
        ("put", "/v1/portal/consents/{purpose}") => {
            let (version, sha256) = caller.notice.clone().expect("an ai_scoring notice");
            (
                Auth::Portal,
                Some(json!({
                    "action": "grant",
                    "notice_version": version,
                    "notice_sha256": sha256,
                })),
                200,
            )
        }
        ("post", "/v1/portal/requests") => (
            Auth::Portal,
            Some(json!({ "kind": "dispute", "message": "Please check my data." })),
            201,
        ),
        ("post", "/v1/portal/erasure") => (Auth::Portal, Some(json!({ "confirm": true })), 200),
        ("delete", "/v1/portal/sessions/current") => (Auth::Portal, None, 204),
        ("post", "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve") => (
            Auth::Staff,
            Some(json!({ "resolution": "confirmed", "response": "Reviewed." })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure") => {
            // Seed another candidate, with a granted AI-scoring consent, so the staff request
            // creates its own erasure receipt and scheduling withdraws that grant.
            let unit = BusinessUnitId::from_uuid(caller.unit().parse().expect("a unit UUID"));
            let seeded_candidate = ats_core::testing::insert_candidate(
                &app.pool,
                own.id,
                unit,
                caller.owner,
                "Switch Staff Erasure Candidate",
                &format!("switch-staff-erasure-{n}-{}@example.com", caller.index),
                common::start_time(),
            )
            .await;
            let candidate = seeded_candidate.to_string();
            caller.created.insert(candidate.clone());
            let granted_at = common::start_time()
                .checked_sub(jiff::SignedDuration::from_hours(1))
                .unwrap();
            let grant = ats_core::testing::ai_feature::append_consent(
                &app.pool,
                own.id,
                unit,
                seeded_candidate,
                ats_core::country_packs::Purpose::AiScoring,
                ats_core::privacy::consents::ConsentAction::Granted,
                1,
                None,
                granted_at,
            )
            .await;
            caller.created.insert(grant.id.to_string());
            caller.candidate = Some(candidate);
            (Auth::Staff, Some(json!({ "confirm": true })), 200)
        }
        ("post", "/v1/me/password") => (
            Auth::Staff,
            Some(json!({
                "current_password": PASSWORDS[0],
                "new_password": PASSWORDS[1],
            })),
            204,
        ),
        ("post", "/v1/auth/password-reset") => (
            Auth::Public,
            Some(json!({ "organization_slug": slug, "email": caller.owner_email })),
            202,
        ),
        ("post", "/v1/auth/password-reset/confirm") => (
            // The token the reset request mailed to the owner captured at that step.
            Auth::Public,
            Some(json!({
                "token": Caller::id(&caller.reset_token, "reset token"),
                "new_password": PASSWORDS[2],
            })),
            204,
        ),
        ("post", "/v1/auth/sessions") => (
            Auth::Public,
            Some(json!({
                "organization_slug": slug,
                "email": caller.owner_email,
                "password": PASSWORDS[2],
            })),
            200,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links") => {
            (Auth::Staff, None, 201)
        }
        ("get", "/v1/business-units/{business_unit_id}/referral-links") => (Auth::Staff, None, 200),
        _ => panic!("no switch request for {method} {path}"),
    };

    // What this step must newly produce, snapshotted before it runs: the mailbox, the stored
    // password hash, the candidate's portal links, and both audit chains.
    let mail_before = email.sent().len();
    let before_hash = if matches!(path, "/v1/me/password" | "/v1/auth/password-reset/confirm") {
        ats_core::testing::password_hash(&app.pool, caller.owner).await
    } else {
        None
    };
    let links_before: BTreeSet<String> = if path == "/v1/portal/links" {
        rows_where(
            &app.pool,
            "portal_links",
            "candidate_id",
            &Caller::id(&caller.candidate, "candidate"),
        )
        .await
        .into_iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
    } else {
        BTreeSet::new()
    };
    let audit_before = if path == "/v1/ai-audit-logs/verify" {
        Some((
            audit_state(&app.pool, &own_id).await,
            audit_state(&app.pool, &tenants[caller.peer_index].id.to_string()).await,
        ))
    } else {
        None
    };

    caller.target_opening = if path.ends_with("/cancel") {
        caller.second_opening.clone()
    } else {
        caller.opening.clone()
    };
    let notice_candidate = if path.ends_with("/privacy-notice") {
        let created = common::call(
            &app.router,
            "POST",
            &format!("/v1/business-units/{}/candidates", caller.unit()),
            &caller.token,
            Some(json!({
                "full_name": "Candidate With an Outstanding Notice",
                "linkedin_url": format!("https://www.linkedin.com/in/notice-switch-{n}-{}", caller.index),
            })),
        ).await;
        assert_eq!(created.status, 201, "{}", created.text);
        let id = created.json()["id"]
            .as_str()
            .expect("a candidate ID")
            .to_owned();
        caller.created.insert(id.clone());
        Some(id)
    } else {
        None
    };
    let uri = match &notice_candidate {
        Some(id) => format!(
            "/v1/business-units/{}/candidates/{id}/privacy-notice",
            caller.unit()
        ),
        None => caller.uri(path),
    };
    let peer = next_peer();
    let method_name = method.to_uppercase();
    let mut request = match auth {
        Auth::Staff => {
            common::session_request(&method_name, &uri, Some(&caller.token), body.as_ref())
        }
        Auth::Public => common::session_request(&method_name, &uri, None, body.as_ref()),
        Auth::Portal => common::portal::portal_request(
            &method_name,
            &uri,
            caller.portal_token.as_deref(),
            body.as_ref(),
            &peer,
        ),
    };
    if path == COPILOT {
        let application = Caller::id(&caller.application, "application");
        let stage = ats_core::testing::system_scalar(&app.pool, &format!(
            "SELECT current_stage_id::text FROM applications WHERE organization_id = '{own_id}' AND id = '{application}'"
        )).await.unwrap();
        ats_core::testing::ai_feature::append_consent(
            &app.pool,
            own.id,
            BusinessUnitId::from_uuid(caller.unit().parse().unwrap()),
            ats_core::ids::CandidateId::from_uuid(
                Caller::id(&caller.candidate, "candidate").parse().unwrap(),
            ),
            ats_core::country_packs::Purpose::InterviewRecording,
            ats_core::privacy::consents::ConsentAction::Granted,
            1,
            None,
            common::start_time(),
        )
        .await;
        let body = format!(
            "--b\r\nContent-Disposition: form-data; name=\"stage_id\"\r\n\r\n{stage}\r\n\
             --b\r\nContent-Disposition: form-data; name=\"interviewer_user_id\"\r\n\r\n{}\r\n\
             --b\r\nContent-Disposition: form-data; name=\"transcript\"; filename=\"meeting.vtt\"\r\n\
             Content-Type: text/vtt\r\n\r\nWEBVTT\n\n00:00.000 --> 00:01.000\nAlex: Hello\r\n--b--\r\n",
            caller.owner
        );
        request.headers_mut().insert(
            "content-type",
            "multipart/form-data; boundary=b".parse().unwrap(),
        );
        *request.body_mut() = axum::body::Body::from(body);
    }
    let response = common::send(&app.router, common::from_peer(request, &peer)).await;
    // Link, reset and invitation messages finish in the background.
    app.background.idle().await;
    // On the single-connection pass, before this step's own stored-row reads: the one
    // connection outside any transaction still has neutral scope, on the same backend.
    if let Some(backend_pid) = app.backend_pid {
        assert_connection_scope_neutral(
            &app.pool,
            backend_pid,
            &format!("{label} switch step {step}: {method_name} {uri}"),
        )
        .await;
    }
    let new_msgs = if matches!(
        path,
        "/v1/business-units/{business_unit_id}/candidates"
            | "/v1/invitations"
            | "/v1/invitations/{invitation_id}/resend"
            | "/v1/portal/links"
            | "/v1/auth/password-reset"
    ) {
        new_messages(email, mail_before)
    } else {
        Vec::new()
    };
    let diagnostic = if (path == "/v1/api-keys" && response.status == 201)
        || (path.contains("/assessment-submissions/") && path.ends_with("/share"))
    {
        "[creation response redacted]"
    } else {
        &response.text
    };
    let what = format!(
        "{label} switch step {step}: {method_name} {uri} as an owner of organization {own_id}: {} {}",
        response.status, diagnostic
    );
    assert_eq!(response.status.as_u16(), status, "{what}");
    let json = if response.text.is_empty() {
        Value::Null
    } else {
        response.json()
    };
    let (name, slug, cap) = settings[&own_id].clone();
    let organization_is_own = |organization: &Value| {
        assert_eq!(organization["id"], own_id.as_str(), "{what}");
        assert_eq!(organization["name"], name.as_str(), "{what}");
        assert_eq!(organization["slug"], slug.as_str(), "{what}");
    };
    // The row this step created or changed, if it names one: `(table, column, value)`.
    let mut stored: Option<(&str, &str, String)> = None;
    // A deletion may leave no row.
    let mut may_be_gone = false;
    match (method, path) {
        ("post", ASSESSMENTS) => {
            let id = json["id"]
                .as_str()
                .expect("assessment submission ID")
                .to_owned();
            caller.created.insert(id.clone());
            caller.assessment_submission = Some(id.clone());
            stored = Some(("assessment_submissions", "id", id));
        }
        ("post", path) if path.contains("/assessment-submissions/") => {
            let id = Caller::id(&caller.assessment_submission, "assessment submission");
            if path.ends_with("/share") {
                assert!(
                    json["url"]
                        .as_str()
                        .unwrap()
                        .contains("/assessments/open#token=")
                );
            } else {
                assert_eq!(json["id"], id.as_str(), "{what}");
            }
            stored = Some(("assessment_submissions", "id", id));
        }
        ("post", IMPORT_PROFILE) => {
            let candidate = json["candidate_id"].as_str().expect("imported candidate");
            let prospect = json["prospect"]["id"].as_str().expect("imported prospect");
            caller
                .created
                .extend([candidate.to_owned(), prospect.to_owned()]);
            stored = Some(("job_prospects", "id", prospect.to_owned()));
        }
        ("put", UPDATE_PROFILE) => {
            assert_eq!(json["headline"], "Engineer", "{what}");
            stored = Some((
                "candidate_sourcing_profiles",
                "candidate_id",
                Caller::id(&caller.candidate, "candidate"),
            ));
        }
        ("post", ADD_PROSPECT) => {
            let id = json["id"].as_str().expect("prospect ID").to_owned();
            assert_eq!(
                json["candidate"]["id"],
                Caller::id(&caller.candidate, "candidate"),
                "{what}"
            );
            caller.created.insert(id.clone());
            caller.prospect = Some(id.clone());
            stored = Some(("job_prospects", "id", id));
        }
        ("post", CREATE_SEQUENCE) => {
            let id = json["id"].as_str().expect("sequence ID").to_owned();
            caller.created.insert(id.clone());
            caller
                .created
                .insert(json["steps"][0]["id"].as_str().expect("step ID").to_owned());
            caller.sequence = Some(id.clone());
            stored = Some(("outreach_sequences", "id", id));
        }
        ("patch", EDIT_SEQUENCE) | ("post", ACTIVATE_SEQUENCE | ARCHIVE_SEQUENCE) => {
            let id = Caller::id(&caller.sequence, "sequence");
            assert_eq!(json["id"], id, "{what}");
            if path == EDIT_SEQUENCE {
                assert_eq!(json["name"], "Updated introduction", "{what}");
            } else {
                assert_eq!(
                    json["status"],
                    if path == ACTIVATE_SEQUENCE {
                        "active"
                    } else {
                        "archived"
                    },
                    "{what}"
                );
            }
            stored = Some(("outreach_sequences", "id", id));
        }
        ("post", PREVIEW_SEQUENCE) => {
            assert_eq!(json["steps"][0]["footer_included"], true, "{what}");
        }
        ("post", DISMISS_PROSPECT) => {
            let id = Caller::id(&caller.prospect, "prospect");
            assert_eq!(json["id"], id, "{what}");
            assert_eq!(json["status"], "dismissed", "{what}");
            stored = Some(("job_prospects", "id", id));
        }
        ("post", COPILOT) => {
            let id = json["id"].as_str().unwrap().to_owned();
            assert_eq!(json["status"], "awaiting_speakers", "{what}");
            caller.created.insert(id.clone());
            caller.recorded_interview = Some(id.clone());
            stored = Some(("interviews", "id", id));
        }
        ("put", SPEAKERS) => {
            let id = Caller::id(&caller.recorded_interview, "recorded interview");
            assert_eq!(json["id"], id, "{what}");
            assert_eq!(json["status"], "ready", "{what}");
            stored = Some(("interview_transcript_segments", "interview_id", id));
        }
        ("delete", RECORDED_INTERVIEW) => {
            let id = Caller::id(&caller.recorded_interview, "recorded interview");
            may_be_gone = true;
            stored = Some(("interviews", "id", id));
        }
        ("post", REVIEW_SPAM) => {
            let id = Caller::id(&caller.spam_cluster, "spam cluster");
            assert_eq!(json["cluster"]["id"], id, "{what}");
            assert_eq!(json["cluster"]["status"], "dismissed", "{what}");
            stored = Some(("spam_cluster_reviews", "cluster_id", id));
        }
        ("post", SCHEDULING_LINKS) => {
            let id = json["id"].as_str().expect("a link ID").to_owned();
            caller.created.insert(id.clone());
            caller.scheduling_link = Some(id.clone());
            // The application's clock dates the expiry; the database's clock judges it.
            ats_core::testing::system_execute(
                &app.pool,
                &format!(
                    "UPDATE scheduling_links SET expires_at = now() + interval '7 days'
                     WHERE id = '{id}'"
                ),
            )
            .await;
            stored = Some(("scheduling_links", "id", id));
        }
        ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend")
        | ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share")
        | ("post", "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel") => {
            let id = Caller::id(&caller.scheduling_link, "scheduling link");
            stored = Some(("scheduling_links", "id", id));
        }
        ("put", "/v1/me/scheduling-preferences") => {
            assert_eq!(json["daily_cap"], caller.index % 20 + 1, "{what}");
            let id = caller.owner.to_string();
            stored = Some(("scheduling_preferences", "user_id", id));
        }
        ("post", "/v1/business-units/{business_unit_id}/interviewer-pools") => {
            let id = json["id"].as_str().expect("a pool ID").to_owned();
            caller.created.insert(id.clone());
            caller.pool = Some(id.clone());
            stored = Some(("interviewer_pools", "id", id));
        }
        ("patch", "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}")
        | ("post", "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive") => {
            let id = Caller::id(&caller.pool, "interviewer pool");
            assert_eq!(json["id"], id.as_str(), "{what}");
            assert_eq!(json["allocation"], "least_busy", "{what}");
            assert_eq!(json["archived_at"].is_null(), method == "patch", "{what}");
            stored = Some(("interviewer_pools", "id", id));
        }
        ("post", "/v1/webhook-endpoints") => {
            let id = json["id"].as_str().expect("an endpoint ID").to_owned();
            caller.created.insert(id.clone());
            caller.webhook = Some(id.clone());
            stored = Some(("webhook_endpoints", "id", id));
        }
        ("patch", "/v1/webhook-endpoints/{endpoint_id}")
        | ("post", "/v1/webhook-endpoints/{endpoint_id}/rotate-secret") => {
            let id = Caller::id(&caller.webhook, "webhook endpoint");
            assert_eq!(json["id"], id.as_str(), "{what}");
            stored = Some(("webhook_endpoints", "id", id));
        }
        ("post", "/v1/webhook-endpoints/{endpoint_id}/test") => {
            let id = json["delivery_id"]
                .as_str()
                .expect("a delivery ID")
                .to_owned();
            caller.created.insert(id.clone());
            stored = Some(("webhook_deliveries", "id", id));
        }
        ("delete", "/v1/webhook-endpoints/{endpoint_id}") => {
            let id = Caller::id(&caller.webhook, "webhook endpoint");
            let left = rows_where(&app.pool, "webhook_endpoints", "id", &id).await;
            assert!(left.is_empty(), "the endpoint is deleted: {what}");
            may_be_gone = true;
            stored = Some(("webhook_endpoints", "id", id));
        }
        ("post", "/v1/api-keys") => {
            let key = &json["api_key"];
            let id = key["id"].as_str().expect("an API key ID").to_owned();
            assert_eq!(key["grant"]["business_unit_id"], caller.unit(), "{what}");
            caller.created.insert(id.clone());
            caller.api_key = Some(id.clone());
            stored = Some(("api_keys", "id", id));
        }
        ("delete", "/v1/api-keys/{api_key_id}") => {
            stored = Some(("api_keys", "id", Caller::id(&caller.api_key, "API key")));
        }
        ("post", "/v1/me/mcp-keys") => {
            let id = json["id"].as_str().expect("an MCP key ID").to_owned();
            caller.created.insert(id.clone());
            caller.mcp_key = Some(id.clone());
            stored = Some(("api_keys", "id", id));
        }
        ("get", "/v1/me/mcp-keys") | ("get", "/v1/mcp-keys") => {
            let items = json["items"].as_array().expect("MCP keys");
            let listed = Caller::id(&caller.mcp_key, "MCP key");
            assert!(
                items.iter().any(|key| key["id"] == listed.as_str()),
                "{what}"
            );
        }
        ("delete", "/v1/me/mcp-keys/{mcp_key_id}") | ("delete", "/v1/mcp-keys/{mcp_key_id}") => {
            stored = Some(("api_keys", "id", Caller::id(&caller.mcp_key, "MCP key")));
        }
        ("post", "/mcp") => assert_eq!(json["result"], json!({}), "{what}"),
        ("get", "/v1/organization") | ("patch", "/v1/organization") => {
            organization_is_own(&json);
            assert_eq!(json["outreach_daily_cap"], cap, "{what}");
        }
        ("get", "/v1/me") => {
            assert_eq!(json["user"]["id"], caller.owner.to_string(), "{what}");
            organization_is_own(&json["organization"]);
        }
        ("post", "/v1/business-units") => {
            let id = json["id"].as_str().expect("a unit ID").to_owned();
            caller.created.insert(id.clone());
            caller.unit = Some(id);
            stored = Some(("business_units", "id", caller.unit()));
        }
        ("patch", "/v1/business-units/{business_unit_id}")
        | ("post", "/v1/business-units/{business_unit_id}/archive")
        | ("post", "/v1/business-units/{business_unit_id}/unarchive") => {
            assert_eq!(json["id"], caller.unit().as_str(), "{what}");
            stored = Some(("business_units", "id", caller.unit()));
        }
        ("post", "/v1/business-units/{business_unit_id}/candidates") => {
            let id = json["id"].as_str().expect("a candidate ID").to_owned();
            assert_eq!(json["business_unit_id"], caller.unit().as_str(), "{what}");
            caller.created.insert(id.clone());
            caller.candidate = Some(id.clone());
            stored = Some(("candidates", "id", id));
        }
        ("patch", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}") => {
            let candidate = Caller::id(&caller.candidate, "candidate");
            assert_eq!(json["id"], candidate.as_str(), "{what}");
            assert_eq!(json["full_name"], "Switched Candidate", "{what}");
            caller.candidate_email = json["email"].as_str().expect("an email").to_owned();
            stored = Some(("candidates", "id", candidate));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
        ) => {
            let candidate = Caller::id(&notice_candidate, "candidate with an outstanding notice");
            assert_eq!(json["id"], candidate.as_str(), "{what}");
            assert_eq!(json["privacy_notice"]["status"], "recorded", "{what}");
            stored = Some(("candidates", "id", candidate));
        }
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export") => {
            let candidate = Caller::id(&caller.candidate, "candidate");
            assert_eq!(json["format"], "talvoro.candidate-export", "{what}");
            assert_eq!(
                json["controller"]["organization_name"],
                name.as_str(),
                "{what}"
            );
            assert_eq!(json["candidate"]["id"], candidate.as_str(), "{what}");
            assert_eq!(
                json["candidate"]["email"],
                caller.candidate_email.as_str(),
                "{what}"
            );
            for collection in ["consents", "ai_evaluations", "requests"] {
                for entry in json[collection].as_array().expect("an export collection") {
                    caller
                        .created
                        .insert(entry["id"].as_str().expect("an export entry ID").to_owned());
                }
            }
            stored = Some(("candidates", "id", candidate));
        }
        (_, path) if path.contains("/offers") => {
            // A share answers with the offer beside its link.
            let json = if path.ends_with("/share") {
                &json["offer"]
            } else {
                &json
            };
            let id = json["id"].as_str().expect("an offer ID").to_owned();
            caller.created.insert(id.clone());
            caller.offer = Some(id.clone());
            caller.offer_revision = json["revision"].as_i64().expect("a revision");
            if let Some(tag) = json["recipient"]["tag"].as_str() {
                caller.offer_recipient_tag = Some(tag.to_owned());
            }
            assert_eq!(
                json["application_id"],
                Caller::id(&caller.application, "application").as_str(),
                "{what}"
            );
            stored = Some(("job_offers", "id", id));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => {
            let id = json["id"].as_str().unwrap().to_owned();
            let applied = json["stage_id"].as_str().unwrap().to_owned();
            caller.created.extend([id.clone(), applied.clone()]);
            caller.applied = Some(applied);
            caller.application = Some(id.clone());
            stored = Some(("applications", "id", id));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links") => {
            let id = json["id"].as_str().expect("a referral link ID").to_owned();
            assert_eq!(json["job_id"], Caller::id(&caller.job, "job"), "{what}");
            caller.created.insert(id.clone());
            stored = Some(("referral_links", "id", id));
        }
        ("get", "/v1/business-units/{business_unit_id}/referral-links") => {
            let items = json["items"].as_array().expect("referral links");
            assert_eq!(items.len(), 1, "exactly the caller's own link: {what}");
            assert_eq!(
                items[0]["job"]["id"],
                Caller::id(&caller.job, "job"),
                "{what}"
            );
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
        ) => {
            let id = json["id"].as_str().expect("a session ID").to_owned();
            caller.created.insert(id.clone());
            caller.created.extend(
                json["timeline"]
                    .as_array()
                    .expect("a timeline")
                    .iter()
                    .map(|entry| entry["id"].as_str().expect("a message ID").to_owned()),
            );
            caller.screening_session = Some(id.clone());
            stored = Some(("messaging_sessions", "id", id));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel",
        ) => {
            let id = Caller::id(&caller.screening_session, "screening session");
            assert_eq!(json["end_reason"], "cancelled", "{what}");
            stored = Some(("messaging_sessions", "id", id));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient",
        ) => {
            let id = Caller::id(&caller.screening_session, "screening session");
            assert_eq!(json["recipient_unverified"], false, "{what}");
            stored = Some(("messaging_sessions", "id", id));
        }
        (
            "put",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
        ) => {
            let id = json["id"].as_str().unwrap().to_owned();
            let attribute = json["attributes"][0]["id"].as_str().unwrap().to_owned();
            caller.created.extend([id.clone(), attribute.clone()]);
            caller.scorecard_template = Some(id.clone());
            caller.scorecard_attribute = Some(attribute);
            stored = Some(("scorecard_templates", "id", id));
        }
        (
            "put",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
        ) => {
            assert_eq!(
                json["panel"][0]["user"]["id"],
                caller.owner.to_string(),
                "{what}"
            );
            assert_eq!(json["panel"][0]["status"], "requested", "{what}");
            stored = Some((
                "scorecard_submissions",
                "application_id",
                Caller::id(&caller.application, "application"),
            ));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
        ) => {
            let submission = &json["stages"][0]["submissions"][0];
            let id = submission["id"].as_str().unwrap().to_owned();
            caller.created.insert(id.clone());
            assert_eq!(submission["notes"], "Switch scorecard", "{what}");
            assert_eq!(json["stages"][0]["locked"], false, "{what}");
            stored = Some(("scorecard_submissions", "id", id));
        }
        ("patch", "/v1/business-units/{business_unit_id}/career-site") => {
            assert_eq!(
                json["career_site_slug"],
                format!("switch-{n}-{}", caller.index).as_str(),
                "{what}"
            );
            stored = Some(("business_units", "id", caller.unit()));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/career-site/revisions"
            | "/v1/business-units/{business_unit_id}/career-site/revisions/generate",
        ) => {
            let id = json["id"].as_str().expect("a revision ID").to_owned();
            caller.created.insert(id.clone());
            if path.ends_with("/revisions") {
                caller.revision = Some(id.clone());
            }
            stored = Some(("career_site_revisions", "id", id));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish",
        ) => {
            assert_eq!(json["status"], "published", "{what}");
            stored = Some((
                "career_site_revisions",
                "id",
                Caller::id(&caller.revision, "revision"),
            ));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages") => {
            let id = json["id"].as_str().unwrap().to_owned();
            caller.created.insert(id.clone());
            caller.stage = Some(id.clone());
            stored = Some(("pipeline_stages", "id", id));
        }
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}")
        | (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive",
        ) => {
            let id = Caller::id(&caller.stage, "stage");
            assert_eq!(json["id"], id, "{what}");
            stored = Some(("pipeline_stages", "id", id));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
        )
        | ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage") =>
        {
            let id = Caller::id(&caller.application, "application");
            let card = if let Some(bulk) = json["bulk_move_id"].as_str() {
                caller.created.insert(bulk.to_owned());
                &json["items"][0]
            } else {
                &json
            };
            assert_eq!(card["id"], id, "{what}");
            caller.created.extend(
                card["history"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["id"].as_str().unwrap().to_owned()),
            );
            stored = Some(("applications", "id", id));
        }
        ("post", "/v1/business-units/{business_unit_id}/assessment-templates") => {
            let id = json["id"].as_str().expect("a template ID").to_owned();
            caller.created.insert(id.clone());
            caller.assessment_template = Some(id.clone());
            stored = Some(("assessment_templates", "id", id));
        }
        ("patch", "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}")
        | (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive",
        ) => {
            let id = Caller::id(&caller.assessment_template, "assessment template");
            assert_eq!(json["id"], id.as_str(), "{what}");
            stored = Some(("assessment_templates", "id", id));
        }
        (
            "put" | "delete",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
        ) => {
            stored = Some(("jobs", "id", Caller::id(&caller.job, "job")));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs") => {
            let id = json["id"].as_str().expect("a job ID").to_owned();
            let opening = json["openings"][0]["id"]
                .as_str()
                .expect("an opening ID")
                .to_owned();
            caller.created.insert(id.clone());
            caller.created.insert(opening.clone());
            caller.job = Some(id);
            caller.opening = Some(opening);
            stored = Some(("jobs", "id", Caller::id(&caller.job, "job")));
        }
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}") => {
            let job = Caller::id(&caller.job, "job");
            assert_eq!(json["id"], job.as_str(), "{what}");
            assert_eq!(json["business_unit_id"], caller.unit().as_str(), "{what}");
            stored = Some(("jobs", "id", job));
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through") => {
            let job = Caller::id(&caller.job, "job");
            assert_eq!(json["id"], job.as_str(), "{what}");
            assert!(json["valid_through"].is_string(), "{what}");
            stored = Some(("jobs", "id", job));
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings") => {
            let job = Caller::id(&caller.job, "job");
            assert_eq!(json["id"], job.as_str(), "{what}");
            for opening in json["openings"].as_array().expect("openings") {
                let id = opening["id"].as_str().unwrap().to_owned();
                if Some(&id) != caller.opening.as_ref() {
                    caller.second_opening = Some(id.clone());
                }
                caller.created.insert(id);
            }
            stored = Some(("job_openings", "job_id", job));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit") => {
            let job = Caller::id(&caller.job, "job");
            assert_eq!(json["id"], job.as_str(), "{what}");
            assert_eq!(json["status"], "pending_approval", "{what}");
            let approval = json["pending_approval"]["id"]
                .as_str()
                .expect("a pending approval ID")
                .to_owned();
            caller.created.insert(approval.clone());
            caller.approval = Some(approval.clone());
            stored = Some(("job_approvals", "id", approval));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw")
        | ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject") => {
            assert_eq!(json["status"], "draft", "{what}");
            assert!(json["pending_approval"].is_null(), "{what}");
            stored = Some((
                "job_approvals",
                "id",
                Caller::id(&caller.approval, "approval"),
            ));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve") => {
            assert_eq!(json["status"], "open", "{what}");
            // The owner approved their own submission (Q1).
            stored = Some((
                "job_approvals",
                "id",
                Caller::id(&caller.approval, "approval"),
            ));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish") => {
            assert_eq!(json["status"], "draft", "{what}");
            stored = Some(("jobs", "id", Caller::id(&caller.job, "job")));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/close") => {
            assert_eq!(json["status"], "closed", "{what}");
            stored = Some(("jobs", "id", Caller::id(&caller.job, "job")));
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill",
        )
        | (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel",
        )
        | (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen",
        ) => {
            assert_eq!(
                json["id"],
                Caller::id(&caller.job, "job").as_str(),
                "{what}"
            );
            stored = Some(("job_openings", "job_id", Caller::id(&caller.job, "job")));
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect") => {
            assert_eq!(json["generation"]["provider"], "fake", "{what}");
            assert!(json["proposal"]["title"].as_str().is_some(), "{what}");
            let record = json["generation"]["usage_record_id"]
                .as_str()
                .expect("a usage record ID")
                .to_owned();
            stored = Some(("llm_usage_records", "id", record));
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions") => {
            let job = Caller::id(&caller.job, "job");
            assert_eq!(json["job_id"], job.as_str(), "{what}");
            caller
                .created
                .insert(json["id"].as_str().expect("a set ID").to_owned());
            stored = Some(("screening_question_sets", "job_id", job));
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings") => {
            let job = Caller::id(&caller.job, "job");
            assert_eq!(json["recency_window_months"], 24, "{what}");
            stored = Some(("jobs", "id", job));
        }
        ("post", "/v1/messaging/accounts") => {
            let id = json["id"].as_str().expect("an account ID").to_owned();
            assert_eq!(json["status"], "active", "{what}");
            caller.created.insert(id.clone());
            caller.account = Some(id.clone());
            stored = Some(("messaging_channel_accounts", "id", id));
        }
        ("patch", "/v1/messaging/accounts/{account_id}")
        | ("post", "/v1/messaging/accounts/{account_id}/disable") => {
            let account = Caller::id(&caller.account, "messaging account");
            assert_eq!(json["id"], account.as_str(), "{what}");
            stored = Some(("messaging_channel_accounts", "id", account));
        }
        ("post", "/v1/invitations") => {
            let id = json["id"].as_str().expect("an invitation ID").to_owned();
            assert_eq!(json["email"], caller.invited_email.as_str(), "{what}");
            caller.created.insert(id.clone());
            caller.invitation = Some(id.clone());
            stored = Some(("invitations", "id", id));
        }
        ("post", "/v1/invitations/{invitation_id}/resend") => {
            let invitation = Caller::id(&caller.invitation, "invitation");
            assert_eq!(json["id"], invitation.as_str(), "{what}");
            assert_eq!(json["email"], caller.invited_email.as_str(), "{what}");
            stored = Some(("invitations", "id", invitation));
        }
        ("delete", "/v1/invitations/{invitation_id}") => {
            may_be_gone = true;
            stored = Some((
                "invitations",
                "id",
                Caller::id(&caller.invitation, "invitation"),
            ));
        }
        ("post", "/v1/invitations/lookup") => {
            assert_eq!(json["organization_name"], name.as_str(), "{what}");
            assert_eq!(json["organization_slug"], slug.as_str(), "{what}");
            assert_eq!(json["email"], caller.invitee_email.as_str(), "{what}");
        }
        ("post", "/v1/invitations/accept") => {
            organization_is_own(&json["organization"]);
            assert_eq!(
                json["user"]["email"],
                caller.invitee_email.as_str(),
                "{what}"
            );
            let id = json["user"]["id"].as_str().expect("a user ID").to_owned();
            caller.created.insert(id.clone());
            caller.invitee = Some(id.clone());
            stored = Some(("users", "id", id));
        }
        ("patch", "/v1/users/{user_id}")
        | ("post", "/v1/users/{user_id}/deactivate")
        | ("post", "/v1/users/{user_id}/reactivate") => {
            let invitee = Caller::id(&caller.invitee, "invitee");
            assert_eq!(json["id"], invitee.as_str(), "{what}");
            stored = Some(("users", "id", invitee));
        }
        ("put", "/v1/users/{user_id}/memberships") => {
            let invitee = Caller::id(&caller.invitee, "invitee");
            assert_eq!(json["id"], invitee.as_str(), "{what}");
            stored = Some(("business_unit_memberships", "user_id", invitee));
        }
        ("put", "/v1/llm-credentials") => {
            assert_eq!(json["model"], caller.model.as_str(), "{what}");
            stored = Some(("llm_credentials", "model", caller.model.clone()));
        }
        ("delete", "/v1/llm-credentials") => {
            may_be_gone = true;
            stored = Some(("llm_credentials", "model", caller.model.clone()));
        }
        ("put" | "delete", "/v1/sso/oidc") | ("post", "/v1/auth/sso/start") => {
            assert_eq!(
                json["type"], "urn:talvoro:problem:enterprise-feature",
                "{what}"
            );
        }
        ("post", "/v1/ai-audit-logs/verify") => {}
        ("post", "/v1/portal/links") => {
            let candidate = Caller::id(&caller.candidate, "candidate");
            stored = Some(("portal_links", "candidate_id", candidate));
        }
        ("post", "/v1/portal/sessions") => {
            let candidate = Caller::id(&caller.candidate, "candidate");
            assert_eq!(
                json["candidate"]["email"],
                caller.candidate_email.as_str(),
                "{what}"
            );
            assert_eq!(
                json["controller"]["organization_name"],
                name.as_str(),
                "{what}"
            );
            let switched_unit = format!("Switched unit {n} {}", caller.index);
            assert_eq!(
                json["controller"]["business_unit_name"],
                switched_unit.as_str(),
                "{what}"
            );
            let notice = &json["notices"]["ai_scoring"];
            caller.notice = Some((
                notice["version"].as_u64().expect("a notice version"),
                notice["sha256"].as_str().expect("a notice hash").to_owned(),
            ));
            caller.portal_token = Some(response.portal_cookie());
            stored = Some(("portal_sessions", "candidate_id", candidate));
        }
        ("put", "/v1/portal/consents/{purpose}") => {
            assert_eq!(json["status"], "active", "{what}");
            let receipt = &json["receipt"];
            assert_eq!(receipt["purpose"], "ai_scoring", "{what}");
            assert_eq!(receipt["action"], "granted", "{what}");
            assert_eq!(receipt["organization_name"], name.as_str(), "{what}");
            let switched_unit = format!("Switched unit {n} {}", caller.index);
            assert_eq!(
                receipt["business_unit_name"],
                switched_unit.as_str(),
                "{what}"
            );
            let (version, sha256) = caller.notice.clone().expect("an ai_scoring notice");
            assert_eq!(receipt["notice"]["version"], version, "{what}");
            assert_eq!(receipt["notice"]["sha256"], sha256.as_str(), "{what}");
            caller.created.insert(
                receipt["consent_id"]
                    .as_str()
                    .expect("a consent ID")
                    .to_owned(),
            );
            stored = Some((
                "privacy_consents",
                "id",
                receipt["consent_id"]
                    .as_str()
                    .expect("a consent ID")
                    .to_owned(),
            ));
        }
        ("post", "/v1/portal/requests") => {
            let id = json["id"].as_str().expect("a request ID").to_owned();
            assert_eq!(
                json["candidate_id"],
                Caller::id(&caller.candidate, "candidate").as_str(),
                "{what}"
            );
            assert_eq!(json["business_unit_id"], caller.unit().as_str(), "{what}");
            caller.created.insert(id.clone());
            caller.request = Some(id.clone());
            stored = Some(("privacy_requests", "id", id));
        }
        ("delete", "/v1/portal/sessions/current") => {
            may_be_gone = true;
            stored = Some((
                "portal_sessions",
                "candidate_id",
                Caller::id(&caller.candidate, "candidate"),
            ));
        }
        ("post", "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve") => {
            let request = Caller::id(&caller.request, "privacy request");
            assert_eq!(json["id"], request.as_str(), "{what}");
            stored = Some(("privacy_requests", "id", request));
        }
        ("post", "/v1/portal/erasure")
        | ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure") => {
            let id = json["request_id"].as_str().expect("an erasure request ID");
            assert_eq!(json["status"], "scheduled", "{what}");
            caller.created.insert(id.to_owned());
            stored = Some(("privacy_requests", "id", id.to_owned()));
        }
        ("post", "/v1/me/password") | ("post", "/v1/auth/password-reset/confirm") => {
            stored = Some(("users", "id", caller.owner.to_string()));
        }
        ("post", "/v1/auth/password-reset") => {
            stored = Some(("password_reset_tokens", "user_id", caller.owner.to_string()));
        }
        ("post", "/v1/auth/sessions") => {
            assert_eq!(json["user"]["id"], caller.owner.to_string(), "{what}");
            organization_is_own(&json["organization"]);
            caller.token = response.session_cookie();
            stored = Some(("sessions", "user_id", caller.owner.to_string()));
        }
        ("delete", "/v1/auth/sessions/current") => {
            may_be_gone = true;
            stored = Some(("sessions", "user_id", caller.owner.to_string()));
        }
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/search") => {
            // The pass's candidate holds no talent-pool consent, so the unit's pool is empty:
            // anyone listed or counted would be someone the caller's search may not reach.
            assert_eq!(json["total"], 0, "{what}");
            assert_eq!(json["items"], json!([]), "{what}");
            assert_eq!(json["next_cursor"], Value::Null, "{what}");
            stored = Some(("audit_logs", "business_unit_id", caller.unit()));
        }
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/lookup") => {
            // Nobody holds the key, and the unit's pool is empty.
            assert_eq!(json["key_kinds"], json!(["email"]), "{what}");
            assert_eq!(json["items"], json!([]), "{what}");
            stored = Some(("audit_logs", "business_unit_id", caller.unit()));
        }
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/natural-search") => {
            // As for the structured search: the unit's pool is empty.
            assert_eq!(json["result"]["total"], 0, "{what}");
            assert_eq!(json["result"]["items"], json!([]), "{what}");
            assert_eq!(json["result"]["next_cursor"], Value::Null, "{what}");
            stored = Some(("audit_logs", "business_unit_id", caller.unit()));
        }
        ("delete", "/v1/me/calendar-connection")
        | ("delete", "/v1/users/{user_id}/calendar-connection") => {
            // The caller's own connection is gone after its own disconnect, and another
            // person's disconnect finds none. The digest compares every other organization's.
            let user = if path == "/v1/me/calendar-connection" {
                caller.owner.to_string()
            } else {
                Caller::id(&caller.invitee, "invitee")
            };
            let left = rows_where(&app.pool, "calendar_connections", "user_id", &user).await;
            assert!(left.is_empty(), "no connection is left: {what}");
        }
        _ => unreachable!(),
    }
    let mut others: BTreeSet<String> = tenants
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != caller.index)
        .flat_map(|(_, tenant)| tenant.ids())
        .collect();
    others.extend(other_created.iter().cloned());
    assert_no_foreign_id(&response, &others, &what);
    if let Some((table, column, value)) = stored {
        let organizations = stored_organizations(&app.pool, table, column, &value).await;
        assert!(
            may_be_gone || !organizations.is_empty(),
            "no {table} row with {column} {value}: {what}"
        );
        for organization in organizations {
            assert_eq!(
                organization, own_id,
                "a {table} row with {column} {value} is stored under another organization: {what}"
            );
        }
    }
    // The end state this step intended, read in system scope: the new field value, the
    // deletion or revocation, the new message and its stored token, or the ended session no
    // longer authenticating. A step that only returned the right status fails here.
    match (method, path) {
        ("post", IMPORT_PROFILE) | ("put", UPDATE_PROFILE) => {
            let candidate = if path == IMPORT_PROFILE {
                json["candidate_id"].as_str().unwrap().to_owned()
            } else {
                Caller::id(&caller.candidate, "candidate")
            };
            let profile = one_row(
                &app.pool,
                "candidate_sourcing_profiles",
                "candidate_id",
                &candidate,
                &what,
            )
            .await;
            assert_eq!(profile["organization_id"], own_id, "{what}");
            if path == IMPORT_PROFILE {
                assert!(!profile["privacy_notice_due_at"].is_null(), "{what}");
            } else {
                assert_eq!(profile["headline"], "Engineer", "{what}");
            }
        }
        ("post", ADD_PROSPECT | DISMISS_PROSPECT) => {
            let id = Caller::id(&caller.prospect, "prospect");
            let row = one_row(&app.pool, "job_prospects", "id", &id, &what).await;
            assert_eq!(
                row["candidate_id"],
                Caller::id(&caller.candidate, "candidate"),
                "{what}"
            );
            assert_eq!(
                row["status"],
                if path == ADD_PROSPECT {
                    "sourced"
                } else {
                    "dismissed"
                },
                "{what}"
            );
        }
        ("post", CREATE_SEQUENCE | ACTIVATE_SEQUENCE | ARCHIVE_SEQUENCE)
        | ("patch", EDIT_SEQUENCE) => {
            let id = Caller::id(&caller.sequence, "sequence");
            let row = one_row(&app.pool, "outreach_sequences", "id", &id, &what).await;
            assert_eq!(row["job_id"], Caller::id(&caller.job, "job"), "{what}");
            assert_eq!(row["name"], json["name"], "{what}");
            assert_eq!(row["status"], json["status"], "{what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/lookup") => {
            let unit = caller.unit();
            let looked_up: Vec<Value> =
                rows_where(&app.pool, "audit_logs", "business_unit_id", &unit)
                    .await
                    .into_iter()
                    .filter(|row| row["action"] == "talent_pool.key_looked_up")
                    .collect();
            assert_eq!(looked_up.len(), 1, "{what}");
            assert_eq!(looked_up[0]["organization_id"], own_id.as_str(), "{what}");
            assert_eq!(looked_up[0]["subject"]["id"], unit.as_str(), "{what}");
            assert_eq!(
                looked_up[0]["details"]["candidate_ids"],
                json!([]),
                "{what}"
            );
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/talent-pool/search"
            | "/v1/business-units/{business_unit_id}/talent-pool/natural-search",
        ) => {
            let unit = caller.unit();
            let searched: Vec<Value> =
                rows_where(&app.pool, "audit_logs", "business_unit_id", &unit)
                    .await
                    .into_iter()
                    .filter(|row| row["action"] == "talent_pool.searched")
                    .collect();
            // The structured search runs first in the pass, so natural search adds a second row.
            let expected = if path.ends_with("/natural-search") {
                2
            } else {
                1
            };
            assert_eq!(searched.len(), expected, "{what}");
            for row in &searched {
                assert_eq!(row["organization_id"], own_id.as_str(), "{what}");
                assert_eq!(row["subject"]["id"], unit.as_str(), "{what}");
                assert_eq!(row["details"]["total"], 0, "{what}");
                assert_eq!(row["details"]["candidate_ids"], json!([]), "{what}");
            }
            // A query embedding the search cached for this unit is the caller's too.
            for organization in stored_organizations(
                &app.pool,
                "talent_query_embeddings",
                "business_unit_id",
                &unit,
            )
            .await
            {
                assert_eq!(organization, own_id, "{what}");
            }
        }
        (
            "put",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
        ) => {
            let row = one_row(
                &app.pool,
                "scorecard_templates",
                "id",
                &Caller::id(&caller.scorecard_template, "template"),
                &what,
            )
            .await;
            assert_eq!(
                row["stage_id"],
                Caller::id(&caller.stage, "stage"),
                "{what}"
            );
            assert_eq!(
                row["attributes"][0]["name"], "Switch communication",
                "{what}"
            );
        }
        (
            "put",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
        )
        | (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
        ) => {
            let application = Caller::id(&caller.application, "application");
            let row = one_row(
                &app.pool,
                "scorecard_submissions",
                "application_id",
                &application,
                &what,
            )
            .await;
            caller
                .created
                .insert(row["id"].as_str().unwrap().to_owned());
            assert_eq!(
                row["interviewer_user_id"],
                caller.owner.to_string(),
                "{what}"
            );
            let application_row =
                one_row(&app.pool, "applications", "id", &application, &what).await;
            if method == "put" {
                assert_eq!(row["status"], "requested", "{what}");
                assert_eq!(application_row["scorecards_requested"], 1, "{what}");
                assert_eq!(application_row["scorecards_submitted"], 0, "{what}");
            } else {
                assert_eq!(row["status"], "submitted", "{what}");
                assert_eq!(row["notes"], "Switch scorecard", "{what}");
                assert_eq!(row["recommendation"], "yes", "{what}");
                assert_eq!(application_row["scorecards_requested"], 0, "{what}");
                assert_eq!(application_row["scorecards_submitted"], 1, "{what}");
            }
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications")
        | (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
        )
        | ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage") =>
        {
            let id = Caller::id(&caller.application, "application");
            let row = one_row(&app.pool, "applications", "id", &id, &what).await;
            let stage = if path
                == "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage"
            {
                Caller::id(&caller.stage, "stage")
            } else {
                Caller::id(&caller.applied, "applied stage")
            };
            assert_eq!(row["current_stage_id"], stage, "{what}");
            assert_eq!(
                row["candidate_id"],
                Caller::id(&caller.candidate, "candidate"),
                "{what}"
            );
        }
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}")
        | (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive",
        ) => {
            let id = Caller::id(&caller.stage, "stage");
            let row = one_row(&app.pool, "pipeline_stages", "id", &id, &what).await;
            assert_eq!(row["name"], "Switched review", "{what}");
            assert_eq!(row["archived_at"].is_null(), method == "patch", "{what}");
        }
        ("patch", "/v1/business-units/{business_unit_id}") => {
            let row = one_row(&app.pool, "business_units", "id", &caller.unit(), &what).await;
            let expected = format!("Switched unit {n} {}", caller.index);
            assert_eq!(row["name"], expected.as_str(), "{what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/archive") => {
            let row = one_row(&app.pool, "business_units", "id", &caller.unit(), &what).await;
            assert!(!row["archived_at"].is_null(), "archived: {what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/unarchive") => {
            let row = one_row(&app.pool, "business_units", "id", &caller.unit(), &what).await;
            assert!(row["archived_at"].is_null(), "unarchived: {what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/candidates") => {
            let token = new_mail_token(
                &new_msgs,
                &caller.candidate_email,
                &name,
                &common::portal::open_path(&slug),
                &what,
            );
            let links = rows_where(
                &app.pool,
                "portal_links",
                "candidate_id",
                &Caller::id(&caller.candidate, "candidate"),
            )
            .await;
            let linked = links
                .iter()
                .find(|row| stores_token(row, "token_sha256", &token, &what));
            assert!(
                linked.is_some(),
                "the privacy notice token is stored for the caller: {what}"
            );
            caller.created.insert(
                linked.unwrap()["id"]
                    .as_str()
                    .expect("a portal link ID")
                    .to_owned(),
            );
        }
        ("patch", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}") => {
            let row = one_row(
                &app.pool,
                "candidates",
                "id",
                &Caller::id(&caller.candidate, "candidate"),
                &what,
            )
            .await;
            assert_eq!(row["full_name"], "Switched Candidate", "{what}");
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
        ) => {
            let row = one_row(
                &app.pool,
                "candidates",
                "id",
                &Caller::id(&notice_candidate, "candidate with an outstanding notice"),
                &what,
            )
            .await;
            assert_eq!(row["privacy_notice_status"], "recorded", "{what}");
            assert_eq!(row["privacy_notice_outcome"], "letter", "{what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export") => {
            let candidate = Caller::id(&caller.candidate, "candidate");
            // Each collection is exactly the candidate's stored rows, no more and no fewer:
            // a collection built from another candidate's rows (this pass's peer, or either
            // caller's candidate of the earlier pass) carries IDs that are not the candidate's.
            for (collection, table) in [
                ("consents", "privacy_consents"),
                ("ai_evaluations", "ai_scoring_audit_logs"),
                ("requests", "privacy_requests"),
            ] {
                let stored_ids: BTreeSet<String> =
                    rows_where(&app.pool, table, "candidate_id", &candidate)
                        .await
                        .into_iter()
                        .map(|row| row["id"].as_str().unwrap().to_owned())
                        .collect();
                let exported_ids: BTreeSet<String> = json[collection]
                    .as_array()
                    .unwrap_or_else(|| panic!("an export {collection} collection: {what}"))
                    .iter()
                    .map(|entry| {
                        entry["id"]
                            .as_str()
                            .unwrap_or_else(|| panic!("an export {collection} entry ID: {what}"))
                            .to_owned()
                    })
                    .collect();
                assert_eq!(
                    exported_ids, stored_ids,
                    "the export {collection} collection is exactly the candidate's stored rows: {what}"
                );
            }
            // A fresh switch candidate has no consents or evaluations yet, no files, and the
            // one request this export itself recorded: `open` in the document, which is built
            // before the download ends, and `completed` in the database afterwards.
            assert!(
                json["consents"]
                    .as_array()
                    .is_some_and(|entries| entries.is_empty()),
                "a fresh candidate has no exported consents: {what}"
            );
            assert!(
                json["ai_evaluations"]
                    .as_array()
                    .is_some_and(|entries| entries.is_empty()),
                "a fresh candidate has no exported evaluations: {what}"
            );
            assert!(
                json["files"]
                    .as_array()
                    .is_some_and(|entries| entries.is_empty()),
                "a fresh candidate has no exported files: {what}"
            );
            let requests = json["requests"].as_array().expect("export requests");
            assert_eq!(
                requests.len(),
                1,
                "exactly the export's own request: {what}"
            );
            assert_eq!(requests[0]["kind"], "export", "{what}");
            assert_eq!(requests[0]["status"], "open", "{what}");
            let stored = one_row(
                &app.pool,
                "privacy_requests",
                "candidate_id",
                &candidate,
                &what,
            )
            .await;
            assert_eq!(stored["status"], "completed", "{what}");
        }
        ("post", path) if path == ASSESSMENTS || path.contains("/assessment-submissions/") => {
            let id = Caller::id(&caller.assessment_submission, "assessment submission");
            let row = one_row(&app.pool, "assessment_submissions", "id", &id, &what).await;
            assert_eq!(row["business_unit_id"], caller.unit(), "{what}");
            assert_eq!(
                row["status"],
                if path.ends_with("/cancel") {
                    "cancelled"
                } else {
                    "invited"
                },
                "{what}"
            );
        }
        (_, path) if path.contains("/assessment-templates") => {
            let id = Caller::id(&caller.assessment_template, "assessment template");
            let row = one_row(&app.pool, "assessment_templates", "id", &id, &what).await;
            assert_eq!(row["business_unit_id"], caller.unit(), "{what}");
            let title = if path.ends_with("/assessment-templates") {
                format!("Profile {}", caller.index)
            } else {
                format!("Updated profile {}", caller.index)
            };
            assert_eq!(row["title"], title, "{what}");
            assert_eq!(
                row["archived_at"].is_string(),
                path.ends_with("/archive"),
                "{what}"
            );
        }
        (
            "put" | "delete",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
        ) => {
            let job = Caller::id(&caller.job, "job");
            let row = one_row(&app.pool, "jobs", "id", &job, &what).await;
            assert_eq!(row["ideal_disc_vector"], json, "{what}");
        }
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}") => {
            let row = one_row(
                &app.pool,
                "jobs",
                "id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert_eq!(row["title"], "Switched job", "{what}");
            assert_eq!(row["status"], "draft", "{what}");
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through") => {
            let row = one_row(
                &app.pool,
                "jobs",
                "id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert!(row["valid_through"].is_string(), "{what}");
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings") => {
            let job = Caller::id(&caller.job, "job");
            let stored_ids: BTreeSet<String> =
                rows_where(&app.pool, "job_openings", "job_id", &job)
                    .await
                    .into_iter()
                    .map(|row| row["id"].as_str().unwrap().to_owned())
                    .collect();
            let response_ids: BTreeSet<String> = json["openings"]
                .as_array()
                .expect("openings")
                .iter()
                .map(|opening| opening["id"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(stored_ids, response_ids, "{what}");
            assert_eq!(stored_ids.len(), 2, "{what}");
            // The request named the job's opening: it survives, and exactly one ID is new.
            let original = Caller::id(&caller.opening, "opening");
            assert!(
                stored_ids.contains(&original),
                "the original opening survives the PUT: {what}"
            );
            assert!(
                response_ids.contains(&original),
                "the original opening is in the response: {what}"
            );
            let new_ids: BTreeSet<&String> =
                stored_ids.iter().filter(|id| *id != &original).collect();
            assert_eq!(new_ids.len(), 1, "exactly one opening ID is new: {what}");
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions") => {
            let row = one_row(
                &app.pool,
                "screening_question_sets",
                "job_id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert_eq!(row["organization_id"], own_id.as_str(), "{what}");
            let expected = format!("Switch question {n} {}?", caller.index);
            assert_eq!(row["questions"][0]["text"], expected.as_str(), "{what}");
        }
        ("post", "/v1/messaging/accounts") | ("patch", "/v1/messaging/accounts/{account_id}") => {
            let row = one_row(
                &app.pool,
                "messaging_channel_accounts",
                "id",
                &Caller::id(&caller.account, "messaging account"),
                &what,
            )
            .await;
            let prefix = if method == "post" {
                "Switch account"
            } else {
                "Switched account"
            };
            let expected = format!("{prefix} {n} {}", caller.index);
            assert_eq!(row["display_name"], expected.as_str(), "{what}");
            // The secrets are stored as ciphertext only.
            assert!(!row.to_string().contains("switch-token"), "{what}");
            assert!(!row.to_string().contains("switch-secret"), "{what}");
        }
        ("post", "/v1/messaging/accounts/{account_id}/disable") => {
            let row = one_row(
                &app.pool,
                "messaging_channel_accounts",
                "id",
                &Caller::id(&caller.account, "messaging account"),
                &what,
            )
            .await;
            assert_eq!(row["status"], "disabled", "{what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect") => {
            // The proposal is stored nowhere on the job: its content is the pre-draft one.
            let row = one_row(
                &app.pool,
                "jobs",
                "id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert_eq!(row["title"], "Switched job", "{what}");
            // Still the criterion the PATCH saved: the proposal is stored nowhere.
            assert_eq!(
                row["requirements_json"]["criteria"]
                    .as_array()
                    .map(Vec::len),
                Some(1),
                "{what}"
            );
            assert_eq!(
                row["requirements_json"]["criteria"][0]["name"], "Rust",
                "{what}"
            );
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit") => {
            let approval = Caller::id(&caller.approval, "approval");
            let row = one_row(&app.pool, "job_approvals", "id", &approval, &what).await;
            assert!(row["decision"].is_null(), "pending: {what}");
            assert_eq!(
                row["submitted_by"]["id"],
                caller.owner.to_string(),
                "{what}"
            );
            let job = one_row(
                &app.pool,
                "jobs",
                "id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert_eq!(job["status"], "pending_approval", "{what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw") => {
            let row = one_row(
                &app.pool,
                "job_approvals",
                "id",
                &Caller::id(&caller.approval, "approval"),
                &what,
            )
            .await;
            assert_eq!(row["decision"], "withdrawn", "{what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject") => {
            let row = one_row(
                &app.pool,
                "job_approvals",
                "id",
                &Caller::id(&caller.approval, "approval"),
                &what,
            )
            .await;
            assert_eq!(row["decision"], "rejected", "{what}");
            assert_eq!(row["comment"], "Not yet.", "{what}");
            assert_eq!(row["decided_by"]["id"], caller.owner.to_string(), "{what}");
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve") => {
            let row = one_row(
                &app.pool,
                "job_approvals",
                "id",
                &Caller::id(&caller.approval, "approval"),
                &what,
            )
            .await;
            assert_eq!(row["decision"], "approved", "{what}");
            assert_eq!(row["self_approved"], true, "{what}");
            let job = one_row(
                &app.pool,
                "jobs",
                "id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert_eq!(job["status"], "open", "{what}");
            assert!(!job["opened_at"].is_null(), "{what}");
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill",
        ) => {
            let row = one_row(
                &app.pool,
                "job_openings",
                "id",
                &Caller::id(&caller.opening, "opening"),
                &what,
            )
            .await;
            assert_eq!(row["status"], "filled", "{what}");
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel",
        ) => {
            let row = one_row(
                &app.pool,
                "job_openings",
                "id",
                &Caller::id(&caller.second_opening, "second opening"),
                &what,
            )
            .await;
            assert_eq!(row["status"], "cancelled", "{what}");
            // The other opening is filled, so the job followed its openings.
            let job = one_row(
                &app.pool,
                "jobs",
                "id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert_eq!(job["status"], "filled", "{what}");
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen",
        ) => {
            let row = one_row(
                &app.pool,
                "job_openings",
                "id",
                &Caller::id(&caller.opening, "opening"),
                &what,
            )
            .await;
            assert_eq!(row["status"], "open", "{what}");
            let job = one_row(
                &app.pool,
                "jobs",
                "id",
                &Caller::id(&caller.job, "job"),
                &what,
            )
            .await;
            assert_eq!(job["status"], "open", "{what}");
            assert!(job["filled_at"].is_null(), "{what}");
        }
        ("patch", "/v1/users/{user_id}") => {
            let row = one_row(
                &app.pool,
                "users",
                "id",
                &Caller::id(&caller.invitee, "invitee"),
                &what,
            )
            .await;
            assert_eq!(row["display_name"], "Switched Invitee", "{what}");
        }
        ("post", "/v1/users/{user_id}/deactivate") => {
            let row = one_row(
                &app.pool,
                "users",
                "id",
                &Caller::id(&caller.invitee, "invitee"),
                &what,
            )
            .await;
            assert_eq!(row["status"], "deactivated", "{what}");
        }
        ("post", "/v1/users/{user_id}/reactivate") => {
            let row = one_row(
                &app.pool,
                "users",
                "id",
                &Caller::id(&caller.invitee, "invitee"),
                &what,
            )
            .await;
            assert_eq!(row["status"], "active", "{what}");
        }
        ("put", "/v1/users/{user_id}/memberships") => {
            let invitee = Caller::id(&caller.invitee, "invitee");
            let memberships =
                rows_where(&app.pool, "business_unit_memberships", "user_id", &invitee).await;
            assert_eq!(memberships.len(), 1, "{what}");
            assert_eq!(memberships[0]["organization_id"], own_id.as_str(), "{what}");
            assert_eq!(
                memberships[0]["business_unit_id"],
                caller.unit().as_str(),
                "{what}"
            );
            assert_eq!(memberships[0]["role"], "recruiter", "{what}");
        }
        ("post", "/v1/invitations") => {
            let token = new_mail_token(
                &new_msgs,
                &caller.invited_email,
                &name,
                ats_core::auth::invitations::ACCEPT_PATH,
                &what,
            );
            let row = one_row(
                &app.pool,
                "invitations",
                "id",
                &Caller::id(&caller.invitation, "invitation"),
                &what,
            )
            .await;
            assert!(
                stores_token(&row, "token_hash", &token, &what),
                "the mailed invitation token is the stored one: {what}"
            );
            assert_eq!(row["email"], caller.invited_email.as_str(), "{what}");
            caller.invitation_token = Some(token);
        }
        ("post", "/v1/invitations/{invitation_id}/resend") => {
            let token = new_mail_token(
                &new_msgs,
                &caller.invited_email,
                &name,
                ats_core::auth::invitations::ACCEPT_PATH,
                &what,
            );
            assert_ne!(
                caller.invitation_token.as_deref(),
                Some(token.as_str()),
                "a resend mails a new token: {what}"
            );
            let row = one_row(
                &app.pool,
                "invitations",
                "id",
                &Caller::id(&caller.invitation, "invitation"),
                &what,
            )
            .await;
            assert!(
                stores_token(&row, "token_hash", &token, &what),
                "the resent token is the stored one: {what}"
            );
            caller.invitation_token = Some(token);
        }
        ("delete", "/v1/invitations/{invitation_id}") => {
            let row = one_row(
                &app.pool,
                "invitations",
                "id",
                &Caller::id(&caller.invitation, "invitation"),
                &what,
            )
            .await;
            assert!(
                !row["revoked_at"].is_null(),
                "the invitation is revoked: {what}"
            );
            assert!(
                row["accepted_at"].is_null(),
                "the invitation was not accepted: {what}"
            );
            let probe = common::send(
                &app.router,
                common::session_request(
                    "POST",
                    "/v1/invitations/lookup",
                    None,
                    Some(&json!({
                        "token": Caller::id(&caller.invitation_token, "invitation token"),
                    })),
                ),
            )
            .await;
            assert_eq!(
                probe.status.as_u16(),
                400,
                "the revoked link is dead: {what}"
            );
        }
        ("post", "/v1/invitations/lookup") => {
            let row = one_row(
                &app.pool,
                "invitations",
                "id",
                &Caller::id(&caller.invitation, "invitation"),
                &what,
            )
            .await;
            assert_eq!(row["email"], caller.invitee_email.as_str(), "{what}");
            assert!(
                stores_token(
                    &row,
                    "token_hash",
                    &Caller::id(&caller.invitation_token, "invitation token"),
                    &what,
                ),
                "the looked-up token is the stored one: {what}"
            );
        }
        ("post", "/v1/invitations/accept") => {
            let row = one_row(
                &app.pool,
                "users",
                "id",
                &Caller::id(&caller.invitee, "invitee"),
                &what,
            )
            .await;
            assert_eq!(row["email"], caller.invitee_email.as_str(), "{what}");
            let invitation = one_row(
                &app.pool,
                "invitations",
                "id",
                &Caller::id(&caller.invitation, "invitation"),
                &what,
            )
            .await;
            assert!(
                !invitation["accepted_at"].is_null(),
                "the accepted invitation is marked accepted: {what}"
            );
        }
        ("delete", "/v1/api-keys/{api_key_id}") => {
            let row = one_row(
                &app.pool,
                "api_keys",
                "id",
                &Caller::id(&caller.api_key, "API key"),
                &what,
            )
            .await;
            assert!(
                !row["revoked_at"].is_null(),
                "the API key is revoked: {what}"
            );
        }
        ("delete", "/v1/me/mcp-keys/{mcp_key_id}") | ("delete", "/v1/mcp-keys/{mcp_key_id}") => {
            let row = one_row(
                &app.pool,
                "api_keys",
                "id",
                &Caller::id(&caller.mcp_key, "MCP key"),
                &what,
            )
            .await;
            assert!(
                !row["revoked_at"].is_null(),
                "the MCP key is revoked: {what}"
            );
        }
        ("put", "/v1/llm-credentials") => {
            let stored_llm =
                rows_where(&app.pool, "llm_credentials", "organization_id", &own_id).await;
            assert_eq!(stored_llm.len(), 1, "{what}");
            assert_eq!(stored_llm[0]["model"], caller.model.as_str(), "{what}");
            assert_eq!(stored_llm[0]["provider"], "anthropic", "{what}");
        }
        ("delete", "/v1/llm-credentials") => {
            let stored_llm =
                rows_where(&app.pool, "llm_credentials", "organization_id", &own_id).await;
            assert!(
                stored_llm.is_empty(),
                "the LLM credentials are deleted: {what}"
            );
        }
        ("post", "/v1/ai-audit-logs/verify") => {
            let (expected, peer) = audit_before.expect("the audit states before the verify");
            assert_eq!(json["verified"], true, "{what}");
            assert_eq!(json["entries"], expected.0, "{what}");
            assert_eq!(json["head"]["chain_seq"], expected.1, "{what}");
            assert_eq!(json["head"]["row_hash"], expected.2.as_str(), "{what}");
            let erased = json["erased_entries"].as_u64().expect("erased entries");
            assert!(erased <= expected.0, "{what}");
            assert!(json.get("first_broken_entry_id").is_none(), "{what}");
            assert!(json.get("broken_reason").is_none(), "{what}");
            assert_ne!(expected.1, peer.1, "distinguishable audit heads: {what}");
            assert_ne!(expected.2, peer.2, "distinguishable audit heads: {what}");
            assert_ne!(expected.0, peer.0, "distinguishable audit counts: {what}");
        }
        ("post", "/v1/portal/links") => {
            let token = new_mail_token(
                &new_msgs,
                &caller.candidate_email,
                &name,
                &common::portal::open_path(&slug),
                &what,
            );
            let candidate = Caller::id(&caller.candidate, "candidate");
            let fresh: Vec<Value> =
                rows_where(&app.pool, "portal_links", "candidate_id", &candidate)
                    .await
                    .into_iter()
                    .filter(|row| !links_before.contains(row["id"].as_str().unwrap_or_default()))
                    .collect();
            assert_eq!(fresh.len(), 1, "one new portal link for the caller: {what}");
            assert_eq!(fresh[0]["organization_id"], own_id.as_str(), "{what}");
            assert_eq!(
                fresh[0]["business_unit_id"],
                caller.unit().as_str(),
                "{what}"
            );
            assert!(
                stores_token(&fresh[0], "token_sha256", &token, &what),
                "the mailed portal token is the stored one: {what}"
            );
            assert_eq!(
                fresh[0]["message_id"],
                new_msgs[0].message_id.as_str(),
                "{what}"
            );
            caller.created.insert(
                fresh[0]["id"]
                    .as_str()
                    .expect("a portal link ID")
                    .to_owned(),
            );
            caller.link_token = Some(token);
        }
        ("put", "/v1/portal/consents/{purpose}") => {
            let row = one_row(
                &app.pool,
                "privacy_consents",
                "id",
                json["receipt"]["consent_id"]
                    .as_str()
                    .expect("a consent ID"),
                &what,
            )
            .await;
            assert_eq!(row["organization_id"], own_id.as_str(), "{what}");
            assert_eq!(
                row["candidate_id"],
                Caller::id(&caller.candidate, "candidate").as_str(),
                "{what}"
            );
            assert_eq!(row["purpose"], "ai_scoring", "{what}");
            assert_eq!(row["action"], "granted", "{what}");
        }
        ("delete", "/v1/portal/sessions/current") => {
            let candidate = Caller::id(&caller.candidate, "candidate");
            let sessions =
                rows_where(&app.pool, "portal_sessions", "candidate_id", &candidate).await;
            assert!(sessions.is_empty(), "the portal session is ended: {what}");
            let probe = common::send(
                &app.router,
                common::portal::portal_request(
                    "GET",
                    "/v1/portal/me",
                    caller.portal_token.as_deref(),
                    None,
                    &next_peer(),
                ),
            )
            .await;
            assert_eq!(
                probe.status.as_u16(),
                401,
                "the ended portal session is dead: {what}"
            );
        }
        ("post", "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve") => {
            let row = one_row(
                &app.pool,
                "privacy_requests",
                "id",
                &Caller::id(&caller.request, "privacy request"),
                &what,
            )
            .await;
            assert_eq!(row["status"], "completed", "{what}");
            assert_eq!(row["resolution"], "confirmed", "{what}");
            assert_eq!(row["response"], "Reviewed.", "{what}");
        }
        ("post", "/v1/portal/erasure")
        | ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure") => {
            let row = one_row(
                &app.pool,
                "privacy_requests",
                "id",
                json["request_id"].as_str().expect("an erasure request ID"),
                &what,
            )
            .await;
            assert_eq!(row["kind"], "erasure", "{what}");
            assert_eq!(row["status"], "scheduled", "{what}");
            assert_eq!(
                row["candidate_id"],
                Caller::id(&caller.candidate, "candidate").as_str(),
                "{what}"
            );
            assert_eq!(row["business_unit_id"], caller.unit().as_str(), "{what}");
            // Scheduling withdraws every active consent at once: the candidate's latest
            // AI-scoring ledger entry, by `occurred_at`, is now a withdrawal after its grant.
            let candidate = Caller::id(&caller.candidate, "candidate");
            let ledger =
                rows_where(&app.pool, "privacy_consents", "candidate_id", &candidate).await;
            let ai_scoring: Vec<&Value> = ledger
                .iter()
                .filter(|entry| entry["purpose"] == "ai_scoring")
                .collect();
            assert!(
                ai_scoring.iter().any(|entry| entry["action"] == "granted"),
                "the candidate had granted ai_scoring before scheduling: {what}"
            );
            let latest = ai_scoring
                .iter()
                .max_by_key(|entry| entry["occurred_at"].as_str().unwrap_or_default())
                .expect("an ai_scoring ledger entry");
            assert_eq!(
                latest["action"], "withdrawn",
                "the latest ai_scoring consent entry is a withdrawal right after scheduling: {what}"
            );
            assert_eq!(latest["organization_id"], own_id.as_str(), "{what}");
            assert_eq!(latest["business_unit_id"], caller.unit().as_str(), "{what}");
            caller.created.insert(
                latest["id"]
                    .as_str()
                    .expect("a consent ledger ID")
                    .to_owned(),
            );
        }
        ("post", "/v1/me/password") => {
            let after = ats_core::testing::password_hash(&app.pool, caller.owner).await;
            assert!(after.is_some(), "the owner keeps a password hash: {what}");
            assert_ne!(
                after, before_hash,
                "the password change stored a new hash: {what}"
            );
            assert_password_is(
                after.as_deref().expect("a stored password hash"),
                PASSWORDS[1],
                PASSWORDS[0],
                &what,
            );
        }
        ("post", "/v1/auth/password-reset") => {
            let token = new_mail_token(
                &new_msgs,
                &caller.owner_email,
                &name,
                ats_core::auth::password_reset::RESET_PATH,
                &what,
            );
            let tokens = rows_where(
                &app.pool,
                "password_reset_tokens",
                "user_id",
                &caller.owner.to_string(),
            )
            .await;
            let matching: Vec<&Value> = tokens
                .iter()
                .filter(|row| stores_token(row, "token_hash", &token, &what))
                .collect();
            assert_eq!(
                matching.len(),
                1,
                "the mailed reset token is stored: {what}"
            );
            assert_eq!(matching[0]["organization_id"], own_id.as_str(), "{what}");
            caller.created.insert(
                matching[0]["id"]
                    .as_str()
                    .expect("a password reset token ID")
                    .to_owned(),
            );
            caller.reset_token = Some(token);
        }
        ("post", "/v1/auth/password-reset/confirm") => {
            let after = ats_core::testing::password_hash(&app.pool, caller.owner).await;
            assert!(after.is_some(), "the owner keeps a password hash: {what}");
            assert_ne!(after, before_hash, "the reset stored a new hash: {what}");
            assert_password_is(
                after.as_deref().expect("a stored password hash"),
                PASSWORDS[2],
                PASSWORDS[1],
                &what,
            );
            let sessions =
                rows_where(&app.pool, "sessions", "user_id", &caller.owner.to_string()).await;
            assert!(
                !sessions.is_empty() && sessions.iter().all(|row| !row["revoked_at"].is_null()),
                "the reset revoked every session: {what}"
            );
            let tokens = rows_where(
                &app.pool,
                "password_reset_tokens",
                "user_id",
                &caller.owner.to_string(),
            )
            .await;
            let presented = tokens
                .iter()
                .filter(|row| {
                    stores_token(
                        row,
                        "token_hash",
                        &Caller::id(&caller.reset_token, "reset token"),
                        &what,
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                presented.len(),
                1,
                "the presented reset token is stored: {what}"
            );
            let token_row = presented[0];
            assert!(
                !token_row["used_at"].is_null(),
                "the reset token is used: {what}"
            );
        }
        ("delete", "/v1/auth/sessions/current") => {
            let sessions =
                rows_where(&app.pool, "sessions", "user_id", &caller.owner.to_string()).await;
            let signed_out = sessions
                .iter()
                .filter(|row| stores_token(row, "token_hash", &caller.token, &what))
                .collect::<Vec<_>>();
            assert_eq!(signed_out.len(), 1, "the signed-out session row: {what}");
            assert!(
                !signed_out[0]["revoked_at"].is_null(),
                "the signed-out session is revoked: {what}"
            );
            let probe = common::send(
                &app.router,
                common::session_request("GET", "/v1/me", Some(&caller.token), None),
            )
            .await;
            assert_eq!(
                probe.status.as_u16(),
                401,
                "the ended session is dead: {what}"
            );
        }
        _ => {}
    }
    stored_settings(&app.pool).await
}

/// No response text contains one of `others`.
fn assert_no_foreign_id(response: &TestResponse, others: &BTreeSet<String>, what: &str) {
    for id in others {
        assert!(
            !response.text.contains(id.as_str()),
            "another organization's ID {id}: {what}"
        );
    }
}

/// The documented writes (every method but `GET`) that are neither in `steps` nor in
/// `excluded`.
fn uncovered_writes(
    steps: &[(&str, &str)],
    excluded: &[(&str, &str, &str)],
) -> Vec<(String, String)> {
    documented_operations()
        .into_iter()
        .filter(|(method, path)| {
            *method != "get"
                && !steps.iter().any(|step| step == &(*method, path.as_str()))
                && !excluded
                    .iter()
                    .any(|&(m, p, _)| m == *method && p == path.as_str())
        })
        .map(|(method, path)| (method.to_owned(), path))
        .collect()
}

/// Every documented write is a step of the tenant switches or an explicit exclusion with a
/// one-line reason, never both; every step and exclusion is a documented operation.
#[test]
fn the_tenant_switches_take_every_documented_write() {
    let missing = uncovered_writes(&SWITCH_STEPS, SWITCH_EXCLUSIONS);
    assert!(
        missing.is_empty(),
        "documented writes neither in the tenant switches nor excluded: {missing:?}"
    );
    let documented = documented_operations();
    for &(method, path, reason) in SWITCH_EXCLUSIONS {
        assert!(
            !reason.trim().is_empty() && !reason.contains('\n'),
            "{method} {path}: a one-line reason"
        );
        assert!(
            !SWITCH_STEPS.contains(&(method, path)),
            "{method} {path} is a step and an exclusion"
        );
    }
    for (method, path) in SWITCH_STEPS.iter().copied().chain(
        SWITCH_EXCLUSIONS
            .iter()
            .map(|&(method, path, _)| (method, path)),
    ) {
        assert!(
            documented.iter().any(|(m, p)| *m == method && p == path),
            "{method} {path} is not a documented operation"
        );
    }
}

/// The check names a write as soon as the pass leaves it out: each write step in turn.
#[test]
fn the_write_check_names_a_dropped_operation() {
    let writes: std::collections::BTreeSet<_> = SWITCH_STEPS
        .into_iter()
        .filter(|(method, _)| *method != "get")
        .collect();
    for (method, path) in writes {
        // The history exercises submit more than once, so drop every occurrence.
        let steps: Vec<_> = SWITCH_STEPS
            .into_iter()
            .filter(|step| *step != (method, path))
            .collect();
        assert_eq!(
            uncovered_writes(&steps, SWITCH_EXCLUSIONS),
            vec![(method.to_owned(), path.to_owned())],
            "without {method} {path}"
        );
    }
}
