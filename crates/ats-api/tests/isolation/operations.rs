//! Zero cross-tenant access through every documented operation (ATS-001 S4 AC 5, spec §12).
//!
//! Each case generates two or three organizations with random business units (some archived,
//! some external clients), users of every role, and memberships. A random principal of one
//! organization then calls **every operation registered on the router** with IDs of another:
//!
//! - an operation whose path or body carries a foreign ID answers `404 not-found` and changes
//!   no row of any organization;
//! - every other operation changes no row of another organization;
//! - no response ever contains an ID of another organization (outside the `instance` member of
//!   a `404`, which echoes the request path).
//!
//! "No row changes" compares a digest of every tenant table, read in system scope, before and
//! after each request. Operations are enumerated from the document, and [`plans`] must have a
//! request builder for each one: the property fails for an operation without one, so a later
//! slice cannot add a route without extending it. Builders put foreign IDs wherever an operation
//! takes one, in the path and in the body (membership units and invitation memberships since
//! ATS-001 S6; key grants when API keys arrive).
//!
//! Since ATS-001 S6 (AC 10) the generated organizations also hold pending invitations with
//! memberships and password reset tokens, so the digest compares rows of `invitations`,
//! `invitation_memberships`, and `password_reset_tokens` too, and the team, invitation, password,
//! and member directory operations are called with the other organization's IDs.
//!
//! Since ATS-002 S2 (AC 7) they also hold candidates in random units, so the digest compares
//! rows of `candidates`, and every candidate operation is called with the other organization's
//! unit and candidate IDs in the path, and with its candidate IDs (and a candidate of another of
//! the caller's own units) under a unit the caller can read.
//!
//! Since ATS-001 S9a (AC 6) every generated organization also stores an LLM configuration with
//! an encrypted key, whose model name carries the organization's ID, so the digest compares
//! `llm_credentials` rows too, and a response that leaked another organization's configuration
//! would carry one of its IDs.
//!
//! Since ATS-002 S3 (AC 10) the digest compares rows of `privacy_consents`, `audit_logs`,
//! `portal_links`, and `portal_sessions` too, and each case also signs a candidate of the
//! caller's organization in to the privacy portal and calls **every portal operation** with that
//! portal session: with the other organization's IDs (a candidate's ledger row among them) where
//! an operation takes one, `404` and no row changes; otherwise no row of another organization
//! changes, and no response names another organization's ID.
//!
//! Since ATS-001 S8a2 (items 5 and 16) each case also calls every operation open to key
//! principals with API keys of each §5.5 grant kind (chosen independently of the
//! operation; the composite foreign key on `api_keys` forbids a stored grant naming
//! another organization's unit, so foreign IDs enter through grant requests and
//! paths, as the plans carry them): a
//! foreign ID answers `404` on the plans that carry one and changes no row, and every
//! operation x grant pair must be exercised by a request that proves scope resolution
//! ran: a `2xx`, or the foreign plan's `404 not-found` (item 16; a `401` counts for
//! nothing, and so does a permission `403`, which is answered before any scope
//! resolution — the §7.5 `users.manage` operations closed to keys until S8a3 are not
//! in that set, and the own-phase operations a key can never pass the permission check
//! of are declared in `run_key_case`, dropped from the expected pairs, and asserted
//! as `403 forbidden` separately). Keys are primed with one use at the fixed test
//! clock first, so recording a use in the same minute writes nothing further.
//!
//! Every unit of every generated organization also holds a previewed import with a row (in the
//! first unit, one that names a candidate), so each import operation is called with a real batch of
//! another organization, also under a unit of the caller, and of another own unit.
//!
//! Since ATS-002 S5 (AC 13) the test AI feature scores the first candidate of every generated
//! organization that has one, so the digest compares rows of `ai_scoring_audit_logs`,
//! `ai_audit_payloads`, and `ai_audit_chain_heads` too; the AI audit log is listed with the other
//! organization's candidate and unit IDs as filters (no entries, nothing changes), and the chain
//! verification never reads or reports another organization's chain. No response names another
//! organization's entry.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_api::openapi;
use ats_core::ids::ImportBatchId;
use ats_core::imports::model::{Mapping, PreviewSummary, RowAction, RowPlan, RowValues};
use ats_core::imports::reader::{Delimiter, Encoding, Format};
use ats_core::repo::imports as store;
use ats_core::testing::TenantDigest;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestRunner};
use serde_json::{Value, json};

use crate::common::world::{self, Tenant, TenantSpec, User};
use crate::common::{self, AuthApp};

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

#[derive(Debug, Clone)]
pub struct Case {
    tenants: Vec<TenantSpec>,
    /// The caller's organization and user (indices wrap around).
    caller: (usize, usize),
    /// Picks the organization whose IDs are injected among the others.
    target: usize,
}

impl Case {
    /// The index of the caller's organization in `tenants`, and of the caller in its users.
    fn caller_indices(&self) -> (usize, usize) {
        let own = self.caller.0 % self.tenants.len();
        (own, self.caller.1 % self.tenants[own].users.len())
    }

    /// The index in `tenants` of the organization whose IDs are injected: never the caller's.
    fn target_index(&self) -> usize {
        let (own, _) = self.caller_indices();
        (own + 1 + self.target % (self.tenants.len() - 1)) % self.tenants.len()
    }
}

fn case() -> impl Strategy<Value = Case> {
    (
        prop::collection::vec(world::tenant(), 2..=3),
        (0usize..3, 0usize..4),
        0usize..2,
    )
        .prop_map(|(tenants, caller, target)| Case {
            tenants,
            caller,
            target,
        })
}

/// One request to make.
struct Plan {
    method: &'static str,
    uri: String,
    body: Option<Value>,
    /// The path or the body carries an ID of another organization: `404`, nothing changes.
    foreign: bool,
    /// A local write whose body must fail validation before changing a row.
    invalid_body: bool,
}

impl Plan {
    fn own(method: &'static str, uri: impl Into<String>, body: Option<Value>) -> Self {
        Self {
            method,
            uri: uri.into(),
            body,
            foreign: false,
            invalid_body: false,
        }
    }

    fn invalid_body(method: &'static str, uri: impl Into<String>, body: Value) -> Self {
        Self {
            invalid_body: true,
            ..Self::own(method, uri, Some(body))
        }
    }

    fn foreign(method: &'static str, uri: impl Into<String>, body: Option<Value>) -> Self {
        Self {
            method,
            uri: uri.into(),
            body,
            foreign: true,
            invalid_body: false,
        }
    }
}

/// Every ID of the target organization a request could name: its units (archived ones too),
/// its first user, its invitations, and its candidates; each also stands in as an ID of the
/// wrong kind, with the organization's own ID.
fn foreign_ids(target: &Tenant) -> Vec<String> {
    let mut ids: Vec<String> = target
        .units
        .iter()
        .map(|unit| unit.id.to_string())
        .collect();
    ids.push(target.id.to_string());
    ids.extend(target.users.iter().take(1).map(|user| user.id.to_string()));
    ids.extend(target.invitations.iter().map(|i| i.id.to_string()));
    ids.extend(target.candidates.iter().map(|c| c.id.to_string()));
    ids
}

/// A unit of the caller's organization that the caller can read (owners and admins: the first
/// unit, which is never archived; members: an active unit of a membership), if any.
fn readable_unit(own: &Tenant, caller: &User) -> Option<ats_core::ids::BusinessUnitId> {
    match caller.role {
        ats_core::auth::OrgRole::Owner | ats_core::auth::OrgRole::Admin => Some(own.units[0].id),
        ats_core::auth::OrgRole::Member => own
            .units
            .iter()
            .find(|unit| !unit.archived && caller.memberships.contains_key(&unit.id))
            .map(|unit| unit.id),
    }
}

/// Whether some unit of the caller's organization lets the caller read the dashboards: an
/// archived one counts only with `business_units.manage`, whose holders read every unit.
fn reads_analytics(own: &Tenant, caller: &User) -> bool {
    use ats_core::auth::permissions::{OrgPermission, Permissions, UnitPermission};

    let permissions = Permissions::for_user(caller.role, &caller.memberships);
    let manages = permissions.has(OrgPermission::BusinessUnitsManage);
    own.units.iter().any(|unit| {
        (manages || !unit.archived) && permissions.has_in(unit.id, UnitPermission::AnalyticsRead)
    })
}

/// The webhook rows of one organization, with IDs derived from its own so that a plan can name
/// them: the endpoint the operations act on, the one a deletion removes, and a finished delivery
/// of the first one.
struct WebhookIds {
    endpoint: uuid::Uuid,
    disposable: uuid::Uuid,
    delivery: uuid::Uuid,
    event: uuid::Uuid,
}

fn webhook_ids(tenant: &Tenant) -> WebhookIds {
    let derived = |salt: u128| uuid::Uuid::from_u128(tenant.id.as_uuid().as_u128() ^ salt);
    WebhookIds {
        endpoint: derived(1),
        disposable: derived(2),
        delivery: derived(3),
        event: derived(4),
    }
}

async fn store_webhooks(pool: &sqlx::PgPool, tenant: &Tenant) {
    let ids = webhook_ids(tenant);
    let creator = tenant.users[0].id.as_uuid();
    let endpoint = "INSERT INTO webhook_endpoints (id, organization_id, url, events, \
        secret_ciphertext, secret_rotated_at, created_by, created_at, updated_by, updated_at) \
        VALUES ($1, talvoro_current_organization(), 'https://hooks.example.com/isolation', \
        ARRAY['job.approval_requested'], '\\x00', now(), $2, now(), $2, now())";
    let event = "INSERT INTO webhook_events (id, organization_id, type, data, created_at) \
        SELECT $1, talvoro_current_organization(), 'webhook.test', '{}', now() \
        WHERE $2::uuid IS NOT NULL";
    let delivery = "INSERT INTO webhook_deliveries (id, organization_id, endpoint_id, event_id, \
        status, attempts, created_at) \
        VALUES ($1, talvoro_current_organization(), $2, \
        (SELECT id FROM webhook_events LIMIT 1), 'succeeded', 1, now())";
    let mut tx = ats_core::testing::tenant_tx(pool, tenant.id).await;
    for (sql, first, second) in [
        (endpoint, ids.endpoint, creator),
        (endpoint, ids.disposable, creator),
        (event, ids.event, creator),
        (delivery, ids.delivery, ids.endpoint),
    ] {
        ats_core::testing::try_execute(&mut tx, sql, first, second)
            .await
            .expect("insert the webhook rows");
    }
    tx.commit().await.expect("commit");
}

fn webhook_plans(method: &str, path: &str, own: &Tenant, target: &Tenant) -> Option<Vec<Plan>> {
    let (mine, theirs) = (webhook_ids(own), webhook_ids(target));
    let root = "/v1/webhook-endpoints";
    let one = |method: &'static str, suffix: &str, body: Option<Value>, endpoint: uuid::Uuid| {
        vec![
            Plan::own(method, format!("{root}/{endpoint}{suffix}"), body.clone()),
            Plan::foreign(method, format!("{root}/{}{suffix}", theirs.endpoint), body),
        ]
    };
    let id = mine.endpoint;
    Some(match (method, path.strip_prefix(root)?) {
        ("get", "") => vec![Plan::own("GET", root, None)],
        ("post", "") => vec![Plan::own(
            "POST",
            root,
            Some(json!({
                "url": "https://hooks.example.com/isolation",
                "events": ["job.approval_requested"],
            })),
        )],
        ("get", "/{endpoint_id}") => one("GET", "", None, id),
        ("patch", "/{endpoint_id}") => {
            one("PATCH", "", Some(json!({ "description": "Isolation" })), id)
        }
        ("delete", "/{endpoint_id}") => one("DELETE", "", None, mine.disposable),
        ("post", "/{endpoint_id}/rotate-secret") => one("POST", "/rotate-secret", None, id),
        ("post", "/{endpoint_id}/test") => one("POST", "/test", None, id),
        ("get", "/{endpoint_id}/deliveries") => one("GET", "/deliveries", None, id),
        ("post", "/{endpoint_id}/deliveries/{delivery_id}/redeliver") => {
            let redeliver = |endpoint: uuid::Uuid, delivery: uuid::Uuid| {
                format!("{root}/{endpoint}/deliveries/{delivery}/redeliver")
            };
            vec![
                Plan::own("POST", redeliver(id, mine.delivery), None),
                Plan::foreign("POST", redeliver(theirs.endpoint, theirs.delivery), None),
                Plan::foreign("POST", redeliver(id, theirs.delivery), None),
            ]
        }
        _ => return None,
    })
}

/// The caller's organization's own channel account, as the path of an operation names it.
fn own_account(own: &Tenant) -> Option<String> {
    Some(own.account.to_string())
}

/// A token that names nothing.
const UNKNOWN_TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// The career site operations (career site spec §7): every foreign ID as the unit; under a unit
/// the caller can read, the other organization's revision; and on the public routes, one
/// organization's slug with another's site slug.
fn career_site_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Option<Vec<Plan>> {
    let site = |organization: &str, site: &str| {
        format!("/v1/public/organizations/{organization}/career-sites/{site}")
    };
    match (method, path) {
        ("get", "/v1/public/organizations/{organization_slug}/career-sites") => {
            return Some(vec![Plan::own(
                "GET",
                format!("/v1/public/organizations/{}/career-sites", own.slug),
                None,
            )]);
        }
        ("get", "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}") => {
            return Some(vec![
                Plan::foreign("GET", site(&own.slug, &target.career_site_slug), None),
                Plan::foreign("GET", site(&target.slug, &own.career_site_slug), None),
                Plan::own("GET", site(&own.slug, &own.career_site_slug), None),
            ]);
        }
        (
            "get",
            "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-form",
        ) => {
            let form = |organization: &str, slug: &str| {
                format!("{}/talent-pool-form", site(organization, slug))
            };
            return Some(vec![
                Plan::foreign("GET", form(&own.slug, &target.career_site_slug), None),
                Plan::foreign("GET", form(&target.slug, &own.career_site_slug), None),
                Plan::own("GET", form(&own.slug, &own.career_site_slug), None),
            ]);
        }
        (
            "post",
            "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
        ) => {
            return Some(vec![Plan::own(
                "POST",
                format!(
                    "{}/talent-pool-submissions",
                    site(&target.slug, &target.career_site_slug)
                ),
                None,
            )]);
        }
        _ => {}
    }
    let suffix = path.strip_prefix("/v1/business-units/{business_unit_id}/career-site")?;
    let theirs = target.career_site_revision.to_string();
    let document = json!({
        "version": 1,
        "theme": { "theme_mode": "light", "brand_primary_color": "#1F6FEB",
            "font_pair": "veytor", "logo_url": null },
        "blocks": [
            { "type": "hero", "headline": "Taken over", "subheadline": "", "cta_label": "Roles" },
            { "type": "open_roles_board", "title": "Roles",
                "filters": { "country": true, "department": true } },
        ],
    });
    let (verb, body) = match (method, suffix) {
        ("get", "" | "/revisions" | "/revisions/{revision_id}") => ("GET", None),
        ("patch", "") => ("PATCH", Some(json!({ "career_site_slug": "taken-over" }))),
        ("post", "/revisions") => (
            "POST",
            Some(json!({ "language": "en-US", "document": document,
                "parent_revision_id": theirs })),
        ),
        ("post", "/revisions/generate") => (
            "POST",
            Some(json!({ "language": "en-US", "prompt": "Take over",
                "parent_revision_id": theirs })),
        ),
        ("post", "/revisions/{revision_id}/publish") => (
            "POST",
            Some(json!({ "expected_published_revision_id": null })),
        ),
        _ => return None,
    };
    let suffix = suffix.replace("{revision_id}", &theirs);
    let under = |unit: &str| format!("/v1/business-units/{unit}/career-site{suffix}");
    let mut plans: Vec<Plan> = foreign_ids(target)
        .into_iter()
        .map(|id| Plan::foreign(verb, under(&id), body.clone()))
        .collect();
    // In the caller's own unit the other organization's revision is named in the path or body:
    // `404` or `403`, and nothing of the other organization changes.
    if let Some(readable) = readable_unit(own, caller) {
        plans.push(Plan::own(verb, under(&readable.to_string()), body));
    }
    Some(plans)
}

/// Probe each live pipeline route with foreign units, and scoped foreign jobs, candidates,
/// stages, and applications when the caller holds the relevant permission in their own unit.
fn pipeline_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    other: &Tenant,
) -> Option<Vec<Plan>> {
    use ats_core::auth::permissions::{Permissions, UnitPermission};

    let foreign = &other.pipeline;
    let primary = &own.pipeline;
    let foreign_unit = other.units[0].id;
    let unit = own.units[0].id;
    let job = foreign.job_id;
    let stage = foreign.applied_stage_id;
    let application = foreign.application_id;
    let candidate = foreign.candidate_id;
    let destination = foreign.interview_stage_id;
    let (verb, suffix, body, permission) = match (method, path) {
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
        ) => (
            "GET",
            format!("/applications/{application}/assessments"),
            None,
            UnitPermission::AssessmentsRead,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
        ) => (
            "POST",
            format!("/applications/{application}/assessments"),
            Some(json!({"template_id": assessment_template_id(other)})),
            UnitPermission::AssessmentsManage,
        ),
        ("get", "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}") => {
            (
                "GET",
                format!(
                    "/assessment-submissions/{}",
                    assessment_submission_id(other)
                ),
                None,
                UnitPermission::AssessmentsRead,
            )
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/resend",
        ) => (
            "POST",
            format!(
                "/assessment-submissions/{}/resend",
                assessment_submission_id(other)
            ),
            Some(json!({})),
            UnitPermission::AssessmentsManage,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/share",
        ) => (
            "POST",
            format!(
                "/assessment-submissions/{}/share",
                assessment_submission_id(other)
            ),
            None,
            UnitPermission::AssessmentsManage,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/cancel",
        ) => (
            "POST",
            format!(
                "/assessment-submissions/{}/cancel",
                assessment_submission_id(other)
            ),
            None,
            UnitPermission::AssessmentsManage,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/void",
        ) => (
            "POST",
            format!(
                "/assessment-submissions/{}/void",
                assessment_submission_id(other)
            ),
            Some(json!({"reason": "wrong_recipient"})),
            UnitPermission::AssessmentsManage,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages") => (
            "GET",
            format!("/jobs/{job}/stages"),
            None,
            UnitPermission::JobsRead,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages") => (
            "POST",
            format!("/jobs/{job}/stages"),
            Some(json!({"name":"Foreign stage","after_stage_id": stage})),
            UnitPermission::JobsManage,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}") => (
            "PATCH",
            format!("/jobs/{job}/stages/{stage}"),
            Some(json!({"name":"Foreign stage","after_stage_id": destination})),
            UnitPermission::JobsManage,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive",
        ) => (
            "POST",
            format!("/jobs/{job}/stages/{stage}/archive"),
            None,
            UnitPermission::JobsManage,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
        ) => (
            "GET",
            format!("/jobs/{job}/stages/{destination}/scorecard-template"),
            None,
            UnitPermission::JobsRead,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
        ) => (
            "PUT",
            format!("/jobs/{job}/stages/{destination}/scorecard-template"),
            Some(json!({"attributes":[{"name":"Communication"}]})),
            UnitPermission::JobsManage,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
        ) => (
            "PUT",
            format!("/applications/{application}/stages/{destination}/panel"),
            Some(json!({"user_ids":[]})),
            UnitPermission::ApplicationsManage,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/scorecards",
        ) => (
            "GET",
            format!("/applications/{application}/scorecards"),
            None,
            UnitPermission::ScorecardsReadAll,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
        ) => (
            "POST",
            format!("/applications/{application}/stages/{destination}/scorecard"),
            Some(json!({"ratings":[],"recommendation":"yes"})),
            UnitPermission::InterviewsFeedbackWrite,
        ),
        ("get", "/v1/business-units/{business_unit_id}/scorecard-requests") => {
            return Some(vec![Plan::foreign(
                "GET",
                format!("/v1/business-units/{foreign_unit}/scorecard-requests"),
                None,
            )]);
        }
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline") => (
            "GET",
            format!("/jobs/{job}/pipeline"),
            None,
            UnitPermission::ApplicationsRead,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline/events") => (
            "GET",
            format!("/jobs/{job}/pipeline/events"),
            None,
            UnitPermission::ApplicationsRead,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => (
            "GET",
            format!("/jobs/{job}/applications?stage_id={stage}"),
            None,
            UnitPermission::ApplicationsRead,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => (
            "POST",
            format!("/jobs/{job}/applications"),
            Some(json!({"candidate_id": candidate})),
            UnitPermission::ApplicationsManage,
        ),
        ("get", "/v1/business-units/{business_unit_id}/applications/{application_id}") => (
            "GET",
            format!("/applications/{application}"),
            None,
            UnitPermission::ApplicationsRead,
        ),
        ("get", "/v1/business-units/{business_unit_id}/applications/{application_id}/fit") => (
            "GET",
            format!("/applications/{application}/fit"),
            None,
            UnitPermission::ApplicationsRead,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate",
        ) => (
            "POST",
            format!("/applications/{application}/fit/evaluate"),
            None,
            UnitPermission::ApplicationsManage,
        ),
        // The list names no other ID: only the foreign unit is a foreign request.
        ("get", "/v1/business-units/{business_unit_id}/spam-clusters") => {
            let mut requests = vec![Plan::foreign(
                "GET",
                format!("/v1/business-units/{foreign_unit}/spam-clusters"),
                None,
            )];
            let permissions = Permissions::for_user(caller.role, &caller.memberships);
            if permissions.has_in(unit, UnitPermission::SpamReview) {
                requests.push(Plan::own(
                    "GET",
                    format!("/v1/business-units/{unit}/spam-clusters"),
                    None,
                ));
            }
            return Some(requests);
        }
        ("get", "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}") => (
            "GET",
            format!("/spam-clusters/{}", uuid::Uuid::nil()),
            None,
            UnitPermission::SpamReview,
        ),
        ("post", "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}/review") => (
            "POST",
            format!("/spam-clusters/{}/review", uuid::Uuid::nil()),
            Some(json!({"decision": "dismiss", "revision": 1, "reject": []})),
            UnitPermission::SpamReview,
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/spam-summary") => (
            "GET",
            format!("/jobs/{job}/spam-summary"),
            None,
            UnitPermission::ApplicationsManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links") => (
            "POST",
            format!("/jobs/{job}/referral-links"),
            None,
            UnitPermission::ReferralsCreate,
        ),
        // The list names no other ID: only the foreign unit is a foreign request.
        ("get", "/v1/business-units/{business_unit_id}/referral-links") => {
            let mut requests = vec![Plan::foreign(
                "GET",
                format!("/v1/business-units/{foreign_unit}/referral-links"),
                None,
            )];
            let permissions = Permissions::for_user(caller.role, &caller.memberships);
            if permissions.has_in(unit, UnitPermission::ReferralsCreate) {
                requests.push(Plan::own(
                    "GET",
                    format!("/v1/business-units/{unit}/referral-links"),
                    None,
                ));
            }
            return Some(requests);
        }
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/intake-drops") => (
            "GET",
            format!("/jobs/{job}/intake-drops"),
            None,
            UnitPermission::ApplicationsRead,
        ),
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents") => (
            "POST",
            format!("/candidates/{candidate}/documents"),
            None,
            UnitPermission::CandidatesManage,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document",
        ) => (
            "PUT",
            format!("/applications/{application}/resume-document"),
            Some(json!({"document_id": "00000000-0000-0000-0000-000000000000"})),
            UnitPermission::ApplicationsManage,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses",
        ) => (
            "GET",
            format!("/candidates/{candidate}/resume-parses"),
            None,
            UnitPermission::CandidatesRead,
        ),
        (
            "get",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}",
        ) => (
            "GET",
            format!("/candidates/{candidate}/resume-parses/00000000-0000-0000-0000-000000000000"),
            None,
            UnitPermission::CandidatesRead,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses",
        ) => (
            "POST",
            format!("/candidates/{candidate}/resume-parses"),
            Some(json!({"document_id": "00000000-0000-0000-0000-000000000000"})),
            UnitPermission::CandidatesManage,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review",
        ) => (
            "POST",
            format!(
                "/candidates/{candidate}/documents/00000000-0000-0000-0000-000000000000/review"
            ),
            Some(json!({"decision": "reject"})),
            UnitPermission::CandidatesManage,
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents") => (
            "GET",
            format!("/candidates/{candidate}/documents"),
            None,
            UnitPermission::CandidatesRead,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download",
        ) => (
            "POST",
            format!(
                "/candidates/{candidate}/documents/00000000-0000-0000-0000-000000000000/download"
            ),
            None,
            UnitPermission::CandidatesRead,
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/applications") => {
            (
                "GET",
                format!("/candidates/{candidate}/applications"),
                None,
                UnitPermission::ApplicationsRead,
            )
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
        ) => (
            "POST",
            format!("/applications/{application}/move-stage"),
            Some(json!({"from_stage_id": stage,"to_stage_id":destination,"expected_revision":0})),
            UnitPermission::ApplicationsManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage") => {
            (
                "POST",
                format!("/jobs/{job}/applications/move-stage"),
                Some(json!({
                    "to_stage_id": destination,
                    "items": [{"application_id": application, "from_stage_id":stage, "expected_revision": 0}],
                })),
                UnitPermission::ApplicationsManage,
            )
        }
        // The seeded offer of each organization carries its application's ID.
        ("get", "/v1/business-units/{business_unit_id}/applications/{application_id}/offers") => (
            "GET",
            format!("/applications/{application}/offers"),
            None,
            UnitPermission::OffersRead,
        ),
        ("post", "/v1/business-units/{business_unit_id}/applications/{application_id}/offers") => (
            "POST",
            format!("/applications/{application}/offers"),
            Some(json!({"job_opening_id": job})),
            UnitPermission::OffersManage,
        ),
        ("get", "/v1/business-units/{business_unit_id}/offers") => {
            let mut requests = vec![Plan::foreign(
                "GET",
                format!("/v1/business-units/{foreign_unit}/offers"),
                None,
            )];
            if Permissions::for_user(caller.role, &caller.memberships)
                .has_in(unit, UnitPermission::OffersRead)
            {
                // Another organization's job as a filter lists nothing of it.
                requests.push(Plan::own(
                    "GET",
                    format!("/v1/business-units/{unit}/offers?job_id={job}"),
                    None,
                ));
            }
            return Some(requests);
        }
        ("get", "/v1/business-units/{business_unit_id}/offers/{offer_id}") => (
            "GET",
            format!("/offers/{application}"),
            None,
            UnitPermission::OffersRead,
        ),
        ("patch", "/v1/business-units/{business_unit_id}/offers/{offer_id}") => (
            "PATCH",
            format!("/offers/{application}"),
            Some(json!({"job_opening_id": job})),
            UnitPermission::OffersManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit") => (
            "POST",
            format!("/offers/{application}/submit"),
            None,
            UnitPermission::OffersManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/recall") => (
            "POST",
            format!("/offers/{application}/recall"),
            None,
            UnitPermission::OffersManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/reopen") => (
            "POST",
            format!("/offers/{application}/reopen"),
            None,
            UnitPermission::OffersManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/withdraw") => (
            "POST",
            format!("/offers/{application}/withdraw"),
            None,
            UnitPermission::OffersManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve") => (
            "POST",
            format!("/offers/{application}/approve"),
            Some(json!({"revision": 1, "recipient_tag": "none"})),
            UnitPermission::OffersApprove,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/reject") => (
            "POST",
            format!("/offers/{application}/reject"),
            Some(json!({"revision": 1, "comment": "No."})),
            UnitPermission::OffersApprove,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/send") => (
            "POST",
            format!("/offers/{application}/send"),
            Some(json!({})),
            UnitPermission::OffersManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend") => (
            "POST",
            format!("/offers/{application}/resend"),
            Some(json!({})),
            UnitPermission::OffersManage,
        ),
        ("post", "/v1/business-units/{business_unit_id}/offers/{offer_id}/share") => (
            "POST",
            format!("/offers/{application}/share"),
            Some(json!({})),
            UnitPermission::OffersManage,
        ),
        ("get", "/v1/me/offer-approvals") => {
            return Some(vec![Plan::own("GET", "/v1/me/offer-approvals", None)]);
        }
        _ => return None,
    };
    let mut requests = vec![Plan::foreign(
        verb,
        format!("/v1/business-units/{foreign_unit}{suffix}"),
        body.clone(),
    )];
    // The search and filter parameters of the board and column reads reach the same statements
    // with another job's identifiers: they answer as the plain reads do.
    let searched = (method == "get"
        && (path.ends_with("/jobs/{job_id}/pipeline")
            || path.ends_with("/jobs/{job_id}/applications")))
    .then(|| {
        let joiner = if suffix.contains('?') { '&' } else { '?' };
        format!("{suffix}{joiner}q=search&scorecards=none")
    });
    if let Some(searched) = &searched {
        requests.push(Plan::foreign(
            verb,
            format!("/v1/business-units/{foreign_unit}{searched}"),
            None,
        ));
    }
    let permissions = Permissions::for_user(caller.role, &caller.memberships);
    if permissions.has_in(unit, permission) {
        let local = format!("/v1/business-units/{unit}");
        requests.push(Plan::foreign(
            verb,
            format!("{local}{suffix}"),
            body.clone(),
        ));
        if let Some(searched) = &searched {
            requests.push(Plan::foreign(verb, format!("{local}{searched}"), None));
        }
        match (method, path) {
            (
                "post",
                "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
            ) => {
                requests.push(Plan::foreign(
                    verb,
                    format!(
                        "{local}/applications/{}/assessments",
                        primary.application_id
                    ),
                    body,
                ));
            }
            (
                "get" | "put",
                "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
            ) => {
                requests.push(Plan::foreign(
                    verb,
                    format!(
                        "{local}/jobs/{}/stages/{destination}/scorecard-template",
                        primary.job_id
                    ),
                    body,
                ));
            }
            (
                "put",
                "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
            ) => {
                requests.push(Plan::foreign(
                    verb,
                    format!(
                        "{local}/applications/{}/stages/{destination}/panel",
                        primary.application_id
                    ),
                    body,
                ));
                requests.push(Plan::own(
                    verb,
                    format!(
                        "{local}/applications/{}/stages/{}/panel",
                        primary.application_id, primary.interview_stage_id
                    ),
                    Some(json!({"user_ids":[other.users[0].id]})),
                ));
            }
            (
                "post",
                "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
            ) => {
                requests.push(Plan::foreign(
                    verb,
                    format!(
                        "{local}/applications/{}/stages/{destination}/scorecard",
                        primary.application_id
                    ),
                    body,
                ));
            }
            ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => {
                requests.push(Plan::foreign(
                    verb,
                    format!("{local}/jobs/{}/applications", primary.job_id),
                    body,
                ));
            }
            (
                "post",
                "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage",
            ) => {
                requests.push(Plan::foreign(
                    verb,
                    format!("{local}/jobs/{}/applications/move-stage", primary.job_id),
                    Some(json!({"to_stage_id": primary.interview_stage_id, "items": [
                        {"application_id": application, "from_stage_id": stage, "expected_revision": 0},
                    ]})),
                ));
            }
            ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}") => {
                requests.push(Plan::foreign(
                    verb,
                    format!("{local}/jobs/{}/stages/{stage}", primary.job_id),
                    body,
                ));
            }
            ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications") => {
                requests.push(Plan::foreign(
                    verb,
                    format!(
                        "{local}/jobs/{}/applications?stage_id={stage}",
                        primary.job_id
                    ),
                    None,
                ));
            }
            ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages") => {
                requests.push(Plan::foreign(
                    verb,
                    format!("{local}/jobs/{}/stages", primary.job_id),
                    body,
                ));
            }
            (
                "post",
                "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
            ) => {
                requests.push(Plan::foreign(
                    verb, format!("{local}/applications/{}/move-stage", primary.application_id),
                    Some(json!({"from_stage_id": primary.applied_stage_id, "to_stage_id": destination, "expected_revision": 0})),
                ));
            }
            _ => {}
        }
    }
    Some(requests)
}

/// Preferences name no ID. Pools are addressed by unit and pool, and a create or a change
/// names users.
fn scheduling_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Option<Vec<Plan>> {
    match (method, path) {
        ("get" | "delete", "/v1/me/calendar-connection") => {
            let verb = if method == "get" { "GET" } else { "DELETE" };
            return Some(vec![Plan::own(verb, path, None)]);
        }
        ("post", "/v1/me/calendar-connection/authorize") => {
            let body = Some(json!({ "provider": "google" }));
            return Some(vec![Plan::own("POST", path, body)]);
        }
        ("get", "/v1/calendar/oauth/callback") => {
            return Some(vec![Plan::own("GET", path, None)]);
        }
        _ => {}
    }
    if path == "/v1/me/scheduling-preferences" {
        return Some(vec![match method {
            "get" => Plan::own("GET", path, None),
            _ => Plan::own(
                "PUT",
                path,
                Some(json!({
                    "time_zone": "Etc/UTC",
                    "weekly_hours": { "tue": [{ "start": "09:00", "end": "12:00" }] },
                })),
            ),
        }]);
    }
    if let Some(plans) = scheduling_link_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    let suffix = path.strip_prefix("/v1/business-units/{business_unit_id}/interviewer-pools")?;
    let (verb, action, body) = match (method, suffix) {
        ("get", "") => ("GET", "", None),
        ("post", "") => (
            "POST",
            "",
            Some(json!({
                "name": "Isolation",
                "allocation": "least_busy",
                "member_user_ids": [caller.id],
            })),
        ),
        ("get", "/{pool_id}") => ("GET", "", None),
        ("patch", "/{pool_id}") => ("PATCH", "", Some(json!({ "allocation": "least_busy" }))),
        ("post", "/{pool_id}/archive") => ("POST", "/archive", None),
        ("get", "/{pool_id}/availability") => ("GET", "/availability", None),
        _ => return None,
    };
    let uri = |unit: &str, pool: uuid::Uuid| {
        let root = format!("/v1/business-units/{unit}/interviewer-pools");
        if suffix.is_empty() {
            root
        } else if action == "/availability" {
            format!(
                "{root}/{pool}{action}?from=2026-03-02T00:00:00Z&to=2026-03-03T00:00:00Z&duration_minutes=60"
            )
        } else {
            format!("{root}/{pool}{action}")
        }
    };
    let unit_id = readable_unit(own, caller).unwrap_or(own.units[0].id);
    let unit = unit_id.to_string();
    let mut plans: Vec<Plan> = foreign_ids(target)
        .into_iter()
        .map(|foreign| Plan::foreign(verb, uri(&foreign, target.interviewer_pool), body.clone()))
        .collect();
    if !suffix.is_empty() {
        use ats_core::auth::permissions::{Permissions, UnitPermission};
        let permission = if verb == "GET" {
            UnitPermission::SchedulingRead
        } else {
            UnitPermission::SchedulingManage
        };
        let held =
            Permissions::for_user(caller.role, &caller.memberships).has_in(unit_id, permission);
        // A caller without the permission is refused with `403` before any lookup, whatever the
        // pool (spec `interview-scheduling.md` §7.1 and S1 item 8): that request has to leak and
        // change nothing, and cannot answer `404`.
        let plan = if held { Plan::foreign } else { Plan::own };
        plans.push(plan(
            verb,
            uri(&unit, target.interviewer_pool),
            body.clone(),
        ));
    }
    // Another organization's user is refused as any user without access is.
    if matches!(verb, "POST" | "PATCH") && action.is_empty() {
        let mut foreign_member = body.clone().unwrap_or_default();
        foreign_member["member_user_ids"] = json!([target.users[0].id]);
        plans.push(Plan::own(
            verb,
            uri(&unit, own.interviewer_pool),
            Some(foreign_member),
        ));
    }
    plans.push(Plan::own(verb, uri(&unit, own.interviewer_pool), body));
    Some(plans)
}

/// Deterministic fixture IDs for the template and its first option.
fn assessment_template_id(tenant: &Tenant) -> uuid::Uuid {
    uuid::Uuid::from_u128(tenant.id.as_uuid().as_u128() ^ 5)
}

fn assessment_option_id(tenant: &Tenant) -> uuid::Uuid {
    uuid::Uuid::from_u128(tenant.id.as_uuid().as_u128() ^ 6)
}

fn assessment_submission_id(tenant: &Tenant) -> uuid::Uuid {
    uuid::Uuid::from_u128(tenant.id.as_uuid().as_u128() ^ 7)
}

fn rejected_template_bodies(method: &'static str, uri: &str, target: &Tenant) -> Vec<Plan> {
    let mut bodies = vec![
        json!({"title": "Changed", "business_unit_id": target.units[0].id}),
        json!({"title": "Changed", "organization_id": target.id}),
        json!({"title": "Changed", "questions": [{
            "type": "single_choice", "prompt": "Why?",
            "options": [{"label": "Yes"}, {"label": "No"}],
            "knockout": {"disqualifying_option_ids": [assessment_option_id(target)]}
        }]}),
    ];
    if method == "POST" {
        bodies[0]["kind"] = json!("disc");
        bodies[1]["kind"] = json!("disc");
        bodies[2]["kind"] = json!("questionnaire");
    }
    bodies
        .into_iter()
        .map(|body| Plan::invalid_body(method, uri, body))
        .collect()
}

/// A real template in the first unit, so a lookup by ID alone would find a foreign row.
async fn seed_assessment_template(pool: &sqlx::PgPool, tenant: &Tenant) {
    let mut tx = ats_core::testing::tenant_tx(pool, tenant.id).await;
    ats_core::testing::try_execute(
        &mut tx,
        &format!("INSERT INTO assessment_templates
            (id, organization_id, business_unit_id, kind, title, language, instructions,
             instrument, questions, created_by, created_at, updated_at)
         VALUES ($1, talvoro_current_organization(), $2, 'questionnaire', 'Profile', 'en-US', '',
                 NULL, jsonb_build_array(jsonb_build_object(
                     'id', gen_random_uuid(), 'type', 'single_choice', 'prompt', 'Why?', 'points', 1,
                     'options', jsonb_build_array(
                         jsonb_build_object('id', '{}'::uuid, 'label', 'Yes', 'correct', true),
                         jsonb_build_object('id', gen_random_uuid(), 'label', 'No')))),
                 jsonb_build_object('kind', 'user', 'id',
                 (SELECT id FROM users WHERE organization_id = talvoro_current_organization() LIMIT 1)),
                 now(), now())", assessment_option_id(tenant)),
        assessment_template_id(tenant),
        tenant.units[0].id.as_uuid(),
    )
    .await
    .expect("seed an assessment template");
    let app = &tenant.pipeline;
    ats_core::testing::try_execute(
        &mut tx,
        &format!("INSERT INTO assessment_submissions
            (id, organization_id, business_unit_id, application_id, candidate_id, job_id, template_id,
             kind, template_snapshot, invited_stage_id, invited_transition_id, expires_at,
             invitation_email, invited_by, created_at, updated_at)
         SELECT $1, organization_id, business_unit_id, '{}', '{}', '{}', id,
                kind, jsonb_build_object('title', title, 'instructions', instructions,
                'language', language, 'questions', questions), '{}', '{}', now() + interval '7 days',
                'no_email', created_by, now(), now()
         FROM assessment_templates WHERE organization_id = talvoro_current_organization()
            AND business_unit_id = $2 AND id = '{}'",
            app.application_id, app.candidate_id, app.job_id, app.applied_stage_id, app.transition_id,
            assessment_template_id(tenant)),
        assessment_submission_id(tenant), tenant.units[0].id.as_uuid(),
    ).await.expect("seed a foreign assessment submission");
    tx.commit().await.expect("commit");
}

/// The ID of the batch seeded in a unit, derived from the unit's so that a plan can name it.
fn import_batch_id(unit: ats_core::ids::BusinessUnitId) -> ImportBatchId {
    ImportBatchId::from_uuid(uuid::Uuid::from_u128(
        unit.as_uuid().as_u128() ^ 0x0001_0000,
    ))
}

/// One previewed batch with a row in every unit. The row of the first unit merges into the
/// pipeline candidate, so the batch also holds its `import_batch_candidates` entry.
// Use the pipeline fixture's stable IDs in these separate tables so the request
// builder can address real rows even when the generated candidate list is empty.
async fn seed_outreach(pool: &sqlx::PgPool, tenant: &Tenant) {
    let mut tx = ats_core::testing::tenant_tx(pool, tenant.id).await;
    let unit = tenant.open_job.unit;
    let candidate = tenant.pipeline.candidate_id;
    let job = tenant.open_job.id;
    let actor = ats_core::repo::candidates::CreatedBy::User(tenant.users[0].id);
    let now = jiff::Timestamp::now();
    ats_core::repo::outreach::save_profile(
        &mut tx,
        unit,
        candidate,
        ats_core::repo::outreach::ProfileWrite {
            facts: &ats_core::repo::outreach::Facts::default(),
            basis: None,
            due_at: None,
            by: actor,
            at: now,
        },
    )
    .await
    .unwrap();
    ats_core::testing::execute_plain(&mut tx, &format!(
        "INSERT INTO job_prospects (organization_id, business_unit_id, id, job_id, candidate_id, status, created_by, created_at, updated_at)
         VALUES ('{}','{unit}','{}','{job}','{candidate}','sourced','{}',now(),now())",
        tenant.id, tenant.pipeline.application_id, json!({"kind":"user","id":tenant.users[0].id})
    )).await;
    ats_core::repo::outreach::create_sequence(
        &mut tx,
        unit,
        &ats_core::repo::outreach::Sequence {
            id: ats_core::ids::OutreachSequenceId::from_uuid(tenant.pipeline.transition_id),
            job,
            name: "Introduction".into(),
            locale: "en-US".into(),
            status: ats_core::outreach::SequenceStatus::Draft,
            steps: vec![ats_core::outreach::Step {
                id: ats_core::ids::OutreachStepId::new(),
                channel: ats_core::outreach::Channel::Email,
                wait_days: 0,
                subject: Some("Hello".into()),
                body: Some("Hello".into()),
                whatsapp_template: None,
            }],
            findings: vec![],
            created_at: now,
            updated_at: now,
        },
        actor,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn seed_imports(pool: &sqlx::PgPool, tenant: &Tenant) {
    let now = jiff::Timestamp::now();
    for (index, unit) in tenant.units.iter().enumerate() {
        let id = import_batch_id(unit.id);
        let candidate = (index == 0).then_some(tenant.pipeline.candidate_id);
        let mut tx = ats_core::testing::tenant_tx(pool, tenant.id).await;
        store::insert(
            &mut tx,
            &store::NewBatch {
                id,
                business_unit_id: unit.id,
                object_key: &format!("orgs/{}/imports/{id}", tenant.id.as_uuid()),
                size_bytes: 10,
                file_digest: &[1; 32],
                created_by: tenant.users[0].id,
                created_at: now,
                expires_at: now + jiff::SignedDuration::from_hours(14 * 24),
            },
        )
        .await
        .expect("seed an import");
        let inspection = store::Inspection {
            format: Format::Csv,
            encoding: Some(Encoding::Utf8),
            delimiter: Some(Delimiter::Semicolon),
            row_count: 1,
            columns: &[],
            suggested_mapping: &Default::default(),
        };
        assert!(
            store::save_inspection(&mut tx, unit.id, id, 0, &inspection, now)
                .await
                .expect("seed an inspection")
        );
        assert!(
            store::save_mapping(
                &mut tx,
                unit.id,
                id,
                0,
                &Mapping::default(),
                &[2; 32],
                false,
                now
            )
            .await
            .expect("seed a mapping")
        );
        let row = RowPlan {
            line: 2,
            values: RowValues::default(),
            action: if candidate.is_some() {
                RowAction::Merge
            } else {
                RowAction::Create
            },
            skip_reason: None,
            errors: Vec::new(),
            warnings: Vec::new(),
            matched_on: Vec::new(),
            target_candidate_id: candidate,
            target_line: None,
        };
        assert!(
            store::publish_preview(
                &mut tx,
                unit.id,
                id,
                1,
                &[row],
                &PreviewSummary::default(),
                now
            )
            .await
            .expect("seed a preview")
        );
        tx.commit().await.expect("commit the import");
    }
}

/// The importer's operations. The batch named is a real one of the other organization, also
/// under an own unit, and a real one of another own unit.
fn import_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Option<Vec<Plan>> {
    use ats_core::auth::permissions::{Permissions, UnitPermission};

    let suffix = path.strip_prefix("/v1/business-units/{business_unit_id}/imports")?;
    let (verb, body) = match (method, suffix) {
        ("get", "" | "/{import_id}" | "/{import_id}/values") => ("GET", None),
        ("get", "/{import_id}/rows" | "/{import_id}/errors.csv") => ("GET", None),
        ("post", "" | "/{import_id}/cancel") => ("POST", None),
        ("post", "/{import_id}/commit") => (
            "POST",
            Some(json!({ "expected_preview_revision": 0, "confirmation_version": 1 })),
        ),
        ("put", "/{import_id}/mapping") => (
            "PUT",
            Some(json!({ "expected_mapping_revision": 1, "mapping": { "fields": {} } })),
        ),
        _ => return None,
    };
    let query = if suffix.ends_with("/values") {
        "?column=0"
    } else {
        ""
    };
    let uri = |unit: ats_core::ids::BusinessUnitId, batch: ImportBatchId| {
        let suffix = suffix.replace("{import_id}", &batch.to_string());
        format!("/v1/business-units/{unit}/imports{suffix}{query}")
    };
    let foreign_unit = target.units[0].id;
    let foreign = import_batch_id(foreign_unit);
    let mut plans = vec![Plan::foreign(
        verb,
        uri(foreign_unit, foreign),
        body.clone(),
    )];
    let permissions = Permissions::for_user(caller.role, &caller.memberships);
    let local = own
        .units
        .iter()
        .find(|unit| !unit.archived && permissions.has_in(unit.id, UnitPermission::ImportsManage));
    if let Some(local) = local {
        if suffix.is_empty() {
            if method == "get" {
                plans.push(Plan::own(verb, uri(local.id, foreign), None));
            }
        } else {
            plans.push(Plan::foreign(verb, uri(local.id, foreign), body.clone()));
            plans.extend(
                own.units
                    .iter()
                    .find(|unit| unit.id != local.id)
                    .map(|unit| {
                        Plan::foreign(verb, uri(local.id, import_batch_id(unit.id)), body.clone())
                    }),
            );
        }
    }
    Some(plans)
}

/// Links are addressed by unit and link, their creation and both lists by application, and a
/// create names a pool or an interviewer.
fn scheduling_link_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Option<Vec<Plan>> {
    let suffix = path.strip_prefix("/v1/business-units/{business_unit_id}/")?;
    let (verb, by_link, action, body) = match (method, suffix) {
        ("post", "applications/{application_id}/scheduling-links") => (
            "POST",
            false,
            "scheduling-links",
            Some(json!({
                "pool_id": own.interviewer_pool,
                "title": "Isolation",
                "duration_minutes": 30,
            })),
        ),
        ("get", "applications/{application_id}/scheduling-links") => {
            ("GET", false, "scheduling-links", None)
        }
        ("get", "applications/{application_id}/interviews") => ("GET", false, "interviews", None),
        ("post", "scheduling-links/{link_id}/resend") => ("POST", true, "resend", Some(json!({}))),
        ("post", "scheduling-links/{link_id}/share") => ("POST", true, "share", None),
        ("post", "scheduling-links/{link_id}/cancel") => ("POST", true, "cancel", None),
        ("post", "interviews/{event_id}/cancel") => {
            ("POST", true, "cancel", Some(json!({ "reopen_link": true })))
        }
        _ => return None,
    };
    let uri = |unit: &str, tenant: &Tenant| {
        let (collection, id) = if suffix.starts_with("interviews/") {
            ("interviews", tenant.scheduled_event)
        } else if by_link {
            ("scheduling-links", tenant.scheduling_link)
        } else {
            ("applications", tenant.pipeline.application_id)
        };
        format!("/v1/business-units/{unit}/{collection}/{id}/{action}")
    };
    let unit_id = readable_unit(own, caller).unwrap_or(own.units[0].id);
    let unit = unit_id.to_string();
    let mut plans: Vec<Plan> = foreign_ids(target)
        .into_iter()
        .map(|foreign| Plan::foreign(verb, uri(&foreign, target), body.clone()))
        .collect();
    let permission = if verb == "GET" {
        ats_core::auth::permissions::UnitPermission::SchedulingRead
    } else {
        ats_core::auth::permissions::UnitPermission::SchedulingManage
    };
    let held = ats_core::auth::permissions::Permissions::for_user(caller.role, &caller.memberships)
        .has_in(unit_id, permission);
    // As for the pools: a caller without the permission is refused with `403` before any lookup,
    // so that request has to leak and change nothing, and cannot answer `404`.
    let plan = if held { Plan::foreign } else { Plan::own };
    plans.push(plan(verb, uri(&unit, target), body.clone()));
    if verb == "POST" && !by_link {
        for (member, id) in [
            ("pool_id", target.interviewer_pool),
            ("interviewer_user_id", target.users[0].id.as_uuid()),
        ] {
            let mut foreign = json!({ "title": "Isolation", "duration_minutes": 30 });
            foreign[member] = json!(id);
            plans.push(Plan::own(verb, uri(&unit, own), Some(foreign)));
        }
    }
    plans.push(Plan::own(verb, uri(&unit, own), body));
    Some(plans)
}

fn recorded_interview_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Option<Vec<Plan>> {
    use ats_core::auth::permissions::{Permissions, UnitPermission};

    let suffix = path.strip_prefix("/v1/business-units/{business_unit_id}/")?;
    let verb = match (method, suffix) {
        ("post", "applications/{application_id}/recorded-interviews/copilot") => "POST",
        (
            "get",
            "applications/{application_id}/recorded-interviews"
            | "recorded-interviews/{interview_id}"
            | "recorded-interviews/{interview_id}/transcript"
            | "recorded-interviews/{interview_id}/recording",
        ) => "GET",
        (
            "delete",
            "recorded-interviews/{interview_id}" | "recorded-interviews/{interview_id}/recording",
        ) => "DELETE",
        (
            "put",
            "recorded-interviews/{interview_id}/speakers"
            | "recorded-interviews/{interview_id}/recording",
        ) => "PUT",
        _ => return None,
    };
    let uri = |unit: &str, tenant: &Tenant| {
        let id = tenant.pipeline.application_id.to_string();
        let route = suffix
            .replace("{application_id}", &id)
            .replace("{interview_id}", &tenant.recorded_interview.to_string());
        format!("/v1/business-units/{unit}/{route}")
    };
    let unit_id = readable_unit(own, caller).unwrap_or(own.units[0].id);
    let unit = unit_id.to_string();
    let mut plans: Vec<_> = foreign_ids(target)
        .into_iter()
        .map(|foreign| Plan::foreign(verb, uri(&foreign, target), None))
        .collect();
    let permission = if verb == "DELETE" {
        UnitPermission::InterviewsManage
    } else {
        UnitPermission::InterviewsFeedbackWrite
    };
    let held = Permissions::for_user(caller.role, &caller.memberships).has_in(unit_id, permission);
    let plan = if held { Plan::foreign } else { Plan::own };
    plans.push(plan(verb, uri(&unit, target), None));
    plans.push(Plan::own(verb, uri(&unit, own), None));
    Some(plans)
}

/// The requests for one documented operation, or `None` when it has no builder. `own` is the
/// caller's organization, for operations that take a foreign ID in the body or a deeper path
/// segment next to an own ID in the path.
fn plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
    n: u32,
) -> Option<Vec<Plan>> {
    if let Some(plans) = recorded_interview_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    if let Some(plans) = scheduling_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    if let Some(plans) = webhook_plans(method, path, own, target) {
        return Some(plans);
    }
    if let Some(plans) = import_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    if let Some(plans) = pipeline_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    if let Some(plans) = privacy_request_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    if let Some(plans) = erasure_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    if let Some(plans) = career_site_plans(method, path, own, caller, target) {
        return Some(plans);
    }
    let under = |prefix: &str, method: &'static str, suffix: &str, body: Option<Value>| {
        foreign_ids(target)
            .into_iter()
            .map(|id| Plan::foreign(method, format!("{prefix}/{id}{suffix}"), body.clone()))
            .collect::<Vec<_>>()
    };
    let per_foreign = |method: &'static str, suffix: &str, body: Option<Value>| {
        under("/v1/business-units", method, suffix, body)
    };
    let outreach_foreign = |method: &'static str, suffix: &str, body: Option<Value>| {
        let mut plans = per_foreign(method, suffix, body.clone());
        if let Some(unit) = readable_unit(own, caller) {
            plans.push(Plan::foreign(
                method,
                format!("/v1/business-units/{unit}{suffix}"),
                body,
            ));
        }
        plans
    };
    // Every foreign ID as the unit of a membership in a body.
    let foreign_memberships = || {
        foreign_ids(target)
            .into_iter()
            .map(|id| json!([{ "business_unit_id": id, "role": "recruiter" }]))
            .collect::<Vec<_>>()
    };
    let email = format!("invitee-{n}-{}@example.com", uuid::Uuid::new_v4().simple());
    // A candidate addressed by its ID: under every foreign ID as the unit (with a foreign
    // candidate, or the organization's ID in its place); under a unit the caller can read, every
    // foreign candidate and a foreign ID of each other kind (organization, unit) as the candidate;
    // and a candidate of another of the caller's own units under that unit.
    let per_candidate = |method: &'static str, suffix: &str, body: Option<Value>| {
        let candidate = target
            .candidates
            .first()
            .map(|c| c.id.to_string())
            .unwrap_or_else(|| target.id.to_string());
        let mut plans: Vec<Plan> = foreign_ids(target)
            .into_iter()
            .map(|unit| {
                Plan::foreign(
                    method,
                    format!("/v1/business-units/{unit}/candidates/{candidate}{suffix}"),
                    body.clone(),
                )
            })
            .collect();
        if let Some(readable) = readable_unit(own, caller) {
            let mut ids: Vec<String> = target.candidates.iter().map(|c| c.id.to_string()).collect();
            ids.push(target.id.to_string());
            ids.push(target.units[0].id.to_string());
            plans.extend(ids.into_iter().map(|id| {
                Plan::foreign(
                    method,
                    format!("/v1/business-units/{readable}/candidates/{id}{suffix}"),
                    body.clone(),
                )
            }));
            plans.extend(
                own.candidates
                    .iter()
                    .filter(|c| c.unit != readable)
                    .take(1)
                    .map(|c| {
                        Plan::foreign(
                            method,
                            format!("/v1/business-units/{readable}/candidates/{}{suffix}", c.id),
                            body.clone(),
                        )
                    }),
            );
        }
        plans
    };
    // Every foreign ID a job route could be given: those of [`foreign_ids`], and the target's
    // jobs and openings.
    let foreign_job_ids = || {
        let mut ids = foreign_ids(target);
        ids.extend(target.jobs.iter().map(|j| j.id.to_string()));
        ids.extend(target.jobs.iter().map(|j| j.opening.to_string()));
        ids.extend([&target.open_job, &target.pending_job].map(|j| j.id.to_string()));
        ids.push(target.pending_approval.to_string());
        ids
    };
    let per_foreign_job_unit = |method: &'static str, suffix: &str, body: Option<Value>| {
        foreign_job_ids()
            .into_iter()
            .map(|id| {
                Plan::foreign(
                    method,
                    format!("/v1/business-units/{id}{suffix}"),
                    body.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    // A job addressed by its ID: under every foreign ID as the unit (with a foreign job, or the
    // organization's ID in its place); under a unit the caller can read, every foreign ID as the
    // job (its jobs and openings, its organization and first unit); and a job of another of the
    // caller's own units under that unit.
    let per_job = |method: &'static str, suffix: &str, body: Option<Value>| {
        let job = target
            .jobs
            .first()
            .map(|j| j.id.to_string())
            .unwrap_or_else(|| target.id.to_string());
        let mut plans: Vec<Plan> = foreign_job_ids()
            .into_iter()
            .map(|unit| {
                Plan::foreign(
                    method,
                    format!("/v1/business-units/{unit}/jobs/{job}{suffix}"),
                    body.clone(),
                )
            })
            .collect();
        if let Some(readable) = readable_unit(own, caller) {
            let mut ids: Vec<String> = target.jobs.iter().map(|j| j.id.to_string()).collect();
            ids.extend(target.jobs.iter().map(|j| j.opening.to_string()));
            ids.extend([&target.open_job, &target.pending_job].map(|j| j.id.to_string()));
            ids.push(target.id.to_string());
            ids.push(target.units[0].id.to_string());
            plans.extend(ids.into_iter().map(|id| {
                Plan::foreign(
                    method,
                    format!("/v1/business-units/{readable}/jobs/{id}{suffix}"),
                    body.clone(),
                )
            }));
            plans.extend(
                own.jobs
                    .iter()
                    .filter(|j| j.unit != readable)
                    .take(1)
                    .map(|j| {
                        Plan::foreign(
                            method,
                            format!("/v1/business-units/{readable}/jobs/{}{suffix}", j.id),
                            body.clone(),
                        )
                    }),
            );
        }
        plans
    };
    let plans = match (method, path) {
        ("get", "/healthz") => vec![Plan::own("GET", "/healthz", None)],
        // A session is not a webhook credential: `401`, also for the other organization's
        // account, and nothing is written.
        ("post", "/v1/webhooks/email/inbound/{adapter}") => vec![Plan::own(
            "POST",
            "/v1/webhooks/email/inbound/generic_json".to_owned(),
            Some(json!({})),
        )],
        ("get" | "post", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}") => {
            let uri = format!("/v1/webhooks/messaging/whatsapp_cloud/{}", target.account);
            let (method, body) = if method == "get" {
                ("GET", None)
            } else {
                ("POST", Some(json!({ "entry": [] })))
            };
            vec![Plan::own(method, uri, body)]
        }
        ("get", "/readyz") => vec![Plan::own("GET", "/readyz", None)],
        ("get", "/openapi.json") => vec![Plan::own("GET", "/openapi.json", None)],
        ("get", "/v1/countries") => vec![Plan::own("GET", "/v1/countries", None)],
        // A catalogue of the build, with no tenant data.
        ("get", "/v1/career-site/inspirations") => vec![Plan::own(
            "GET",
            "/v1/career-site/inspirations?vertical=other",
            None,
        )],
        ("get", "/v1/edition") => vec![Plan::own("GET", "/v1/edition", None)],
        ("get", "/v1/auth/sso/callback") => {
            vec![Plan::own("GET", "/v1/auth/sso/callback", None)]
        }
        ("get", "/v1/sso/oidc") => vec![Plan::own("GET", "/v1/sso/oidc", None)],
        ("post", "/v1/auth/sso/start") => vec![Plan::own(
            "POST",
            "/v1/auth/sso/start",
            Some(json!({ "organization_slug": &own.slug, "email": &caller.email })),
        )],
        ("put", "/v1/sso/oidc") => vec![Plan::own(
            "PUT",
            "/v1/sso/oidc",
            Some(json!({
                "issuer": format!("https://{}.example.com/", own.slug),
                "client_id": own.id.to_string(),
                "client_secret": "test-secret",
                "allowed_email_domains": ["example.com"],
                "enabled": true,
            })),
        )],
        ("delete", "/v1/sso/oidc") => vec![Plan::own("DELETE", "/v1/sso/oidc", None)],
        ("get", "/v1/countries/{country_code}/privacy-profile") => {
            vec![Plan::own("GET", "/v1/countries/DE/privacy-profile", None)]
        }
        ("get", "/v1/countries/{country_code}/job-profile") => {
            vec![Plan::own("GET", "/v1/countries/DE/job-profile", None)]
        }
        ("get", "/v1/export-files/interview-recording/{token}") => {
            vec![Plan::own(
                "GET",
                format!("/v1/export-files/interview-recording/{}", target.id),
                None,
            )]
        }
        ("get", "/v1/files/{token}") => {
            vec![Plan::own("GET", format!("/v1/files/{}", target.id), None)]
        }
        // Signing in to the other organization with one of its users' emails and a wrong
        // password: `401`, and nothing of that organization changes.
        ("post", "/v1/auth/sessions") => vec![Plan::own(
            "POST",
            "/v1/auth/sessions",
            Some(json!({
                "organization_slug": target.slug,
                "email": target.users[0].email,
                "password": "not the password at all",
            })),
        )],
        ("delete", "/v1/auth/sessions/current") => {
            vec![Plan::own("DELETE", "/v1/auth/sessions/current", None)]
        }
        ("get", "/v1/me") => vec![Plan::own("GET", "/v1/me", None)],
        ("get", "/v1/organization") => vec![Plan::own("GET", "/v1/organization", None)],
        ("patch", "/v1/organization") => vec![Plan::own(
            "PATCH",
            "/v1/organization",
            Some(json!({ "name": format!("Renamed {n}") })),
        )],
        ("get", "/v1/roles") => vec![Plan::own("GET", "/v1/roles", None)],
        ("get", "/v1/license") => vec![Plan::own("GET", "/v1/license", None)],
        ("get", "/v1/business-units") => vec![
            Plan::own("GET", "/v1/business-units", None),
            Plan::own("GET", "/v1/business-units?include_archived=true", None),
        ],
        ("post", "/v1/business-units") => vec![Plan::own(
            "POST",
            "/v1/business-units",
            Some(json!({ "name": format!("New {n}"), "country_code": "BR" })),
        )],
        ("get", "/v1/business-units/{business_unit_id}") => per_foreign("GET", "", None),
        ("patch", "/v1/business-units/{business_unit_id}") => per_foreign(
            "PATCH",
            "",
            Some(json!({ "name": "Taken over", "is_external_client": false })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/archive") => {
            per_foreign("POST", "/archive", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/unarchive") => {
            per_foreign("POST", "/unarchive", None)
        }
        ("get", "/v1/business-units/{business_unit_id}/members") => {
            per_foreign("GET", "/members", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/inbound-email") => {
            per_foreign("POST", "/inbound-email", None)
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review",
        ) => per_candidate(
            "POST",
            "/documents/00000000-0000-0000-0000-000000000000/review",
            Some(json!({ "decision": "reject" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates") => {
            let mut plans = per_foreign("GET", "/candidates", None);
            plans.push(Plan::foreign(
                "GET",
                format!(
                    "/v1/business-units/{}/candidates?include_anonymized=true&limit=100",
                    target.units[0].id
                ),
                None,
            ));
            plans
        }
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/rediscovery") => {
            per_job("GET", "/rediscovery", None)
        }
        (
            "get",
            "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add-plan",
        ) => per_foreign(
            "GET",
            "/rediscovery-suggestions/00000000-0000-0000-0000-000000000000/add-plan",
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add",
        ) => per_foreign(
            "POST",
            "/rediscovery-suggestions/00000000-0000-0000-0000-000000000000/add",
            Some(json!({ "plan_token": "none" })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/dismiss",
        ) => per_foreign(
            "POST",
            "/rediscovery-suggestions/00000000-0000-0000-0000-000000000000/dismiss",
            None,
        ),
        ("post", "/v1/business-units/{business_unit_id}/crm/import-profile") => outreach_foreign(
            "POST",
            "/crm/import-profile",
            Some(
                json!({"job_id":target.open_job.id.to_string(),"full_name":"Matrix Prospect","email":"matrix-prospect@example.test"}),
            ),
        ),
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects") => {
            let body = Some(json!({"candidate_id":target.pipeline.candidate_id}));
            let mut probes = per_job("POST", "/prospects", body.clone());
            if readable_unit(own, caller) == Some(own.open_job.unit) {
                probes.push(Plan::foreign(
                    "POST",
                    format!(
                        "/v1/business-units/{}/jobs/{}/prospects",
                        own.open_job.unit, own.open_job.id
                    ),
                    body,
                ));
            }
            probes
        }
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects") => {
            per_job("GET", "/prospects", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/prospects/{prospect_id}/dismiss") => {
            outreach_foreign(
                "POST",
                &format!("/prospects/{}/dismiss", target.pipeline.application_id),
                None,
            )
        }
        (
            "get",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile",
        ) => outreach_foreign(
            "GET",
            &format!(
                "/candidates/{}/sourcing-profile",
                target.pipeline.candidate_id
            ),
            None,
        ),
        (
            "put",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile",
        ) => outreach_foreign(
            "PUT",
            &format!(
                "/candidates/{}/sourcing-profile",
                target.pipeline.candidate_id
            ),
            Some(json!({"headline":"Engineer"})),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences") => {
            per_job("GET", "/outreach-sequences", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences") => {
            per_job(
                "POST",
                "/outreach-sequences",
                Some(
                    json!({"name":"Hello","locale":"en-US","steps":[{"channel":"email","wait_days":0,"subject":"Hello","body":"Hello"}]}),
                ),
            )
        }
        ("get", "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}") => {
            outreach_foreign(
                "GET",
                &format!("/outreach-sequences/{}", target.pipeline.transition_id),
                None,
            )
        }
        ("patch", "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}") => {
            outreach_foreign(
                "PATCH",
                &format!("/outreach-sequences/{}", target.pipeline.transition_id),
                Some(json!({"name":"Updated"})),
            )
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/activate",
        ) => outreach_foreign(
            "POST",
            &format!(
                "/outreach-sequences/{}/activate",
                target.pipeline.transition_id
            ),
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/archive",
        ) => outreach_foreign(
            "POST",
            &format!(
                "/outreach-sequences/{}/archive",
                target.pipeline.transition_id
            ),
            None,
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/preview",
        ) => {
            let body = Some(json!({"prospect_id":target.pipeline.application_id}));
            let mut probes = outreach_foreign(
                "POST",
                &format!(
                    "/outreach-sequences/{}/preview",
                    target.pipeline.transition_id
                ),
                body.clone(),
            );
            if readable_unit(own, caller) == Some(own.open_job.unit) {
                probes.push(Plan::foreign(
                    "POST",
                    format!(
                        "/v1/business-units/{}/outreach-sequences/{}/preview",
                        own.open_job.unit, own.pipeline.transition_id
                    ),
                    body,
                ));
                probes.push(Plan::foreign(
                    "POST",
                    format!(
                        "/v1/business-units/{}/outreach-sequences/{}/preview",
                        own.open_job.unit, target.pipeline.transition_id
                    ),
                    Some(json!({"prospect_id":own.pipeline.application_id})),
                ));
            }
            probes
        }
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/lookup") => {
            per_foreign("POST", "/talent-pool/lookup", Some(json!({ "key": email })))
        }
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/search") => per_foreign(
            "POST",
            "/talent-pool/search",
            Some(json!({ "semantic_text": "engineer", "filter": {} })),
        ),
        ("post", "/v1/business-units/{business_unit_id}/talent-pool/natural-search") => {
            per_foreign(
                "POST",
                "/talent-pool/natural-search",
                Some(json!({ "query": "engineer" })),
            )
        }
        ("post", "/v1/business-units/{business_unit_id}/candidates") => per_foreign(
            "POST",
            "/candidates",
            Some(json!({ "full_name": "Taken Over", "email": email, "country_code": "DE" })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}") => {
            per_candidate("GET", "", None)
        }
        ("patch", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}") => {
            per_candidate(
                "PATCH",
                "",
                Some(json!({ "full_name": "Taken Over", "country_code": "US" })),
            )
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
        ) => per_candidate(
            "POST",
            "/privacy-notice",
            Some(json!({ "received_via": "letter", "given_on": "2026-11-30" })),
        ),
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal",
        ) => per_candidate(
            "POST",
            "/consents/ai_scoring/withdrawal",
            Some(json!({
                "received_via": "letter", "received_on": "2026-11-30",
                "identity_checked": true,
            })),
        ),
        ("get", "/v1/privacy/code-channel") => {
            vec![Plan::own("GET", "/v1/privacy/code-channel", None)]
        }
        ("put", "/v1/privacy/code-channel") => vec![Plan::own(
            "PUT",
            "/v1/privacy/code-channel",
            Some(json!({ "daily_ceiling": 100 })),
        )],
        // No path ID: an email of neither organization deletes nothing.
        ("post", "/v1/privacy/application-submission-erasures") => vec![Plan::own(
            "POST",
            "/v1/privacy/application-submission-erasures",
            Some(json!({ "email": "nobody@example.com", "identity_checked": true })),
        )],
        ("get", "/v1/privacy/confirmation-emails") => {
            vec![Plan::own("GET", "/v1/privacy/confirmation-emails", None)]
        }
        ("put", "/v1/privacy/confirmation-emails") => vec![Plan::own(
            "PUT",
            "/v1/privacy/confirmation-emails",
            Some(json!({ "daily_ceiling": 100 })),
        )],
        ("put", "/v1/privacy/code-channel/today") => vec![Plan::own(
            "PUT",
            "/v1/privacy/code-channel/today",
            Some(json!({ "today_ceiling": 500 })),
        )],
        // Jobs (job requisitions spec §7.1, ATS-003 S1 AC 10): every foreign ID, a foreign job
        // and opening among them, as the unit; and under a unit the caller can read, every
        // foreign ID as the job.
        ("get", "/v1/business-units/{business_unit_id}/assessment-templates") => {
            per_foreign("GET", "/assessment-templates", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/assessment-templates") => {
            let mut plans = per_foreign(
                "POST",
                "/assessment-templates",
                Some(json!({"kind": "disc", "title": "Profile"})),
            );
            if caller.role != ats_core::auth::OrgRole::Member {
                let uri = format!(
                    "/v1/business-units/{}/assessment-templates",
                    own.units[0].id
                );
                plans.extend(rejected_template_bodies("POST", &uri, target));
            }
            plans
        }
        ("get", "/v1/business-units/{business_unit_id}/assessment-instruments/talvoro-disc-v1") => {
            per_foreign("GET", "/assessment-instruments/talvoro-disc-v1", None)
        }
        (
            "get" | "patch",
            "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}",
        )
        | (
            "post",
            "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive",
        ) => {
            let (verb, suffix, body) = match method {
                "get" => ("GET", "", None),
                "patch" => ("PATCH", "", Some(json!({"title": "Changed"}))),
                _ => ("POST", "/archive", None),
            };
            let template = assessment_template_id(target);
            let mut plans = per_foreign(
                verb,
                &format!("/assessment-templates/{template}{suffix}"),
                body.clone(),
            );
            if let Some(unit) = readable_unit(own, caller) {
                for id in [template, target.id.as_uuid(), target.units[0].id.as_uuid()] {
                    plans.push(Plan::foreign(
                        verb,
                        format!("/v1/business-units/{unit}/assessment-templates/{id}{suffix}"),
                        body.clone(),
                    ));
                }
                if unit != own.units[0].id {
                    plans.push(Plan::foreign(
                        verb,
                        format!(
                            "/v1/business-units/{unit}/assessment-templates/{}{suffix}",
                            assessment_template_id(own)
                        ),
                        body,
                    ));
                }
            }
            if method == "patch" && caller.role != ats_core::auth::OrgRole::Member {
                let uri = format!(
                    "/v1/business-units/{}/assessment-templates/{}",
                    own.units[0].id,
                    assessment_template_id(own)
                );
                plans.extend(rejected_template_bodies("PATCH", &uri, target));
            }
            plans
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile") => {
            let mut weights = json!({"d": 3, "i": 1, "s": 1, "c": 1});
            let mut plans = per_job("PUT", "/ideal-disc-profile", Some(weights.clone()));
            if caller.role != ats_core::auth::OrgRole::Member {
                weights["job_id"] = json!(target.open_job.id);
                plans.push(Plan::invalid_body(
                    "PUT",
                    format!(
                        "/v1/business-units/{}/jobs/{}/ideal-disc-profile",
                        own.open_job.unit, own.open_job.id
                    ),
                    weights,
                ));
            }
            plans
        }
        ("delete", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile") => {
            per_job("DELETE", "/ideal-disc-profile", None)
        }
        ("get", "/v1/business-units/{business_unit_id}/jobs") => {
            let mut plans = per_foreign_job_unit("GET", "/jobs", None);
            plans.push(Plan::foreign(
                "GET",
                format!(
                    "/v1/business-units/{}/jobs?status=draft&limit=100",
                    target.units[0].id
                ),
                None,
            ));
            plans
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs") => {
            let body = json!({ "title": "Taken Over", "location_country_code": "BR" });
            let mut plans = per_foreign_job_unit("POST", "/jobs", Some(body));
            // A foreign opening named in the body of a creation in a readable unit: it is no
            // opening of the new job, so nothing of the other organization changes.
            if let Some(readable) = readable_unit(own, caller) {
                plans.extend(target.jobs.iter().take(1).map(|job| {
                    Plan::own(
                        "POST",
                        format!("/v1/business-units/{readable}/jobs"),
                        Some(json!({ "title": "Mine", "openings": [{ "id": job.opening }] })),
                    )
                }));
            }
            plans
        }
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}") => per_job("GET", "", None),
        ("patch", "/v1/business-units/{business_unit_id}/jobs/{job_id}") => per_job(
            "PATCH",
            "",
            Some(json!({ "title": "Taken Over", "location_country_code": "US" })),
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through") => per_job(
            "PUT",
            "/valid-through",
            Some(json!({ "valid_through": null })),
        ),
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings") => {
            let mut plans = per_job("PUT", "/openings", Some(json!([{}])));
            // The caller's own job with the other organization's opening in the body: that
            // opening is not the job's, so nothing of the other organization changes.
            if let Some(readable) = readable_unit(own, caller) {
                for mine in own.jobs.iter().filter(|j| j.unit == readable).take(1) {
                    plans.extend(target.jobs.iter().take(1).map(|theirs| {
                        Plan::own(
                            "PUT",
                            format!("/v1/business-units/{readable}/jobs/{}/openings", mine.id),
                            Some(json!([{ "id": mine.opening }, { "id": theirs.opening }])),
                        )
                    }));
                }
            }
            plans
        }
        // Jobs (job requisitions spec §7.7, ATS-003 S4): a draft is read, the gateway is
        // called, and one audit row is written in the caller's tenant only.
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect") => per_job(
            "POST",
            "/architect",
            Some(json!({ "brief": "Draft this role" })),
        ),
        // Jobs (job requisitions spec §7.4, §7.5, ATS-003 S3): a transition is addressed like any
        // job operation: a foreign job (the target's open and pending ones among them) is `404`
        // before any permission. The caller's own job with the other organization's approval or
        // opening named is no foreign job: it changes nothing of the other organization.
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit") => {
            per_job("POST", "/submit", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw") => {
            per_job("POST", "/withdraw", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish") => {
            per_job("POST", "/unpublish", None)
        }
        ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/close") => {
            per_job("POST", "/close", None)
        }
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/approvals") => {
            per_job("GET", "/approvals", None)
        }
        (
            "post",
            verb @ ("/v1/business-units/{business_unit_id}/jobs/{job_id}/approve"
            | "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject"),
        ) => {
            let (suffix, body) = if verb.ends_with("/approve") {
                (
                    "/approve",
                    json!({ "approval_id": target.pending_approval, "comment": "Taken over" }),
                )
            } else {
                (
                    "/reject",
                    json!({ "approval_id": target.pending_approval, "comment": "Taken over" }),
                )
            };
            let mut plans = per_job("POST", suffix, Some(body.clone()));
            if let Some(readable) = readable_unit(own, caller)
                && own.pending_job.unit == readable
            {
                plans.push(Plan::own(
                    "POST",
                    format!(
                        "/v1/business-units/{readable}/jobs/{}{suffix}",
                        own.pending_job.id
                    ),
                    Some(body),
                ));
            }
            plans
        }
        (
            "post",
            verb
            @ ("/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill"
            | "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel"
            | "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen"),
        ) => {
            let operation = verb.rsplit('/').next().unwrap();
            let foreign_opening = target
                .jobs
                .first()
                .map_or(target.open_job.opening, |job| job.opening);
            let suffix = format!("/openings/{foreign_opening}/{operation}");
            let mut plans = per_job("POST", &suffix, None);
            if let Some(readable) = readable_unit(own, caller) {
                for mine in [&own.open_job, &own.pending_job]
                    .into_iter()
                    .filter(|j| j.unit == readable)
                {
                    plans.push(Plan::own(
                        "POST",
                        format!(
                            "/v1/business-units/{readable}/jobs/{}/openings/{foreign_opening}/{operation}",
                            mine.id
                        ),
                        None,
                    ));
                }
            }
            plans
        }
        // The public job pages (spec §7.6): the organization's own slug with its own open job;
        // another organization's open job under this slug, and this one's under another's, is
        // the same `404` as no job at all.
        ("get", "/v1/public/organizations/{organization_slug}/jobs") => vec![Plan::own(
            "GET",
            format!("/v1/public/organizations/{}/jobs", own.slug),
            None,
        )],
        // Another organization's unit site under this slug is the same `404` as no site.
        ("get", "/v1/public/organizations/{organization_slug}/feeds/jobs.xml") => vec![
            Plan::foreign(
                "GET",
                format!(
                    "/v1/public/organizations/{}/feeds/jobs.xml?career_site={}",
                    own.slug, target.slug
                ),
                None,
            ),
            Plan::own(
                "GET",
                format!("/v1/public/organizations/{}/feeds/jobs.xml", own.slug),
                None,
            ),
        ],
        ("get", "/v1/public/organizations/{organization_slug}/jobs/{job_id}") => vec![
            Plan::foreign(
                "GET",
                format!(
                    "/v1/public/organizations/{}/jobs/{}",
                    own.slug, target.open_job.id
                ),
                None,
            ),
            Plan::foreign(
                "GET",
                format!(
                    "/v1/public/organizations/{}/jobs/{}",
                    target.slug, own.open_job.id
                ),
                None,
            ),
            Plan::foreign(
                "GET",
                format!(
                    "/v1/public/organizations/{}/jobs/{}",
                    own.slug, target.pending_job.id
                ),
                None,
            ),
            Plan::own(
                "GET",
                format!(
                    "/v1/public/organizations/{}/jobs/{}",
                    own.slug, own.open_job.id
                ),
                None,
            ),
        ],
        ("get", "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form") => [
            (&own.slug, target.open_job.id),
            (&target.slug, own.open_job.id),
        ]
        .into_iter()
        .map(|(slug, job)| {
            Plan::foreign(
                "GET",
                format!("/v1/public/organizations/{slug}/jobs/{job}/application-form"),
                None,
            )
        })
        .chain([Plan::own(
            "GET",
            format!(
                "/v1/public/organizations/{}/jobs/{}/application-form",
                own.slug, own.open_job.id
            ),
            None,
        )])
        .collect(),
        // A wrong current password: `401`; only the login throttle (no tenant table) changes.
        ("post", "/v1/me/password") => vec![Plan::own(
            "POST",
            "/v1/me/password",
            Some(json!({
                "current_password": "not the password at all",
                "new_password": "a long new password",
            })),
        )],
        // A reset for an address the other organization does not have: `202`, nothing of it
        // changes. (A reset for one of its users would rightly store a token there.)
        ("post", "/v1/auth/password-reset") => vec![Plan::own(
            "POST",
            "/v1/auth/password-reset",
            Some(json!({ "organization_slug": target.slug, "email": email })),
        )],
        ("post", "/v1/auth/password-reset/confirm") => vec![Plan::own(
            "POST",
            "/v1/auth/password-reset/confirm",
            Some(json!({ "token": UNKNOWN_TOKEN, "new_password": "a long new password" })),
        )],
        ("get", "/v1/api-keys") => vec![Plan::own("GET", "/v1/api-keys", None)],
        ("post", "/v1/api-keys") => {
            let grant = |unit| {
                json!({
                    "name": "Isolation request",
                    "grant": { "role": "recruiter", "business_unit_id": unit },
                })
            };
            let mut plans = vec![Plan::own(
                "POST",
                "/v1/api-keys",
                Some(json!({
                    "name": "Isolation request", "grant": { "role": "admin" },
                })),
            )];
            plans.extend(
                target
                    .units
                    .iter()
                    .map(|unit| Plan::foreign("POST", "/v1/api-keys", Some(grant(unit.id)))),
            );
            plans
        }
        ("delete", "/v1/api-keys/{api_key_id}") => vec![
            Plan::own("DELETE", format!("/v1/api-keys/{}", own.api_key), None),
            Plan::foreign("DELETE", format!("/v1/api-keys/{}", target.api_key), None),
        ],
        ("get", "/v1/me/mcp-keys") => vec![Plan::own("GET", "/v1/me/mcp-keys", None)],
        ("post", "/v1/me/mcp-keys") => vec![Plan::own(
            "POST",
            "/v1/me/mcp-keys",
            Some(json!({
                "name": "Isolation request",
                "expires_at": "2026-02-01T00:00:00Z",
                "current_password": "not the password of anyone",
            })),
        )],
        ("delete", "/v1/me/mcp-keys/{mcp_key_id}") => vec![Plan::foreign(
            "DELETE",
            format!("/v1/me/mcp-keys/{}", target.mcp_key),
            None,
        )],
        ("get", "/v1/mcp-keys") => vec![Plan::own("GET", "/v1/mcp-keys", None)],
        ("delete", "/v1/mcp-keys/{mcp_key_id}") => vec![
            Plan::own("DELETE", format!("/v1/mcp-keys/{}", own.mcp_key), None),
            Plan::foreign("DELETE", format!("/v1/mcp-keys/{}", target.mcp_key), None),
        ],
        ("get", "/v1/me/gate-proposals") => {
            vec![Plan::own("GET", "/v1/me/gate-proposals", None)]
        }
        ("post", "/v1/me/gate-proposals/{proposal_id}/confirm") => vec![Plan::foreign(
            "POST",
            format!("/v1/me/gate-proposals/{}/confirm", target.gate_proposal),
            None,
        )],
        ("delete", "/v1/me/gate-proposals/{proposal_id}") => vec![Plan::foreign(
            "DELETE",
            format!("/v1/me/gate-proposals/{}", target.gate_proposal),
            None,
        )],
        // A tool's foreign ID answers inside a `200`: `tests/mcp.rs` covers it.
        ("post", "/mcp") => vec![Plan::own(
            "POST",
            "/mcp",
            Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })),
        )],
        ("get", "/v1/invitations") => vec![Plan::own("GET", "/v1/invitations", None)],
        ("post", "/v1/invitations") => {
            let mut plans: Vec<Plan> = foreign_memberships()
                .into_iter()
                .map(|memberships| {
                    Plan::foreign(
                        "POST",
                        "/v1/invitations",
                        Some(json!({
                            "email": email,
                            "org_role": "member",
                            "memberships": memberships,
                        })),
                    )
                })
                .collect();
            plans.push(Plan::own(
                "POST",
                "/v1/invitations",
                Some(json!({ "email": email, "org_role": "member" })),
            ));
            plans
        }
        ("post", "/v1/invitations/{invitation_id}/resend") => {
            under("/v1/invitations", "POST", "/resend", None)
        }
        ("delete", "/v1/invitations/{invitation_id}") => {
            under("/v1/invitations", "DELETE", "", None)
        }
        // Looking up the other organization's real token is read-only; an unknown one is `400`.
        ("post", "/v1/invitations/lookup") => {
            let mut plans = vec![Plan::own(
                "POST",
                "/v1/invitations/lookup",
                Some(json!({ "token": UNKNOWN_TOKEN })),
            )];
            plans.extend(target.invitations.iter().take(1).map(|invitation| {
                Plan::own(
                    "POST",
                    "/v1/invitations/lookup",
                    Some(json!({ "token": invitation.token })),
                )
            }));
            plans
        }
        // Accepting an unknown token: `400`, and no user appears anywhere.
        ("post", "/v1/invitations/accept") => vec![Plan::own(
            "POST",
            "/v1/invitations/accept",
            Some(json!({
                "token": UNKNOWN_TOKEN,
                "display_name": "Someone",
                "password": "a long new password",
            })),
        )],
        ("get", "/v1/users") => vec![
            Plan::own("GET", "/v1/users", None),
            Plan::own("GET", "/v1/users?status=deactivated", None),
        ],
        ("patch", "/v1/users/{user_id}") => under(
            "/v1/users",
            "PATCH",
            "",
            // A display-name change: a promotion is `403` for an API key before the tenant
            // check (P16), which would prove nothing about isolation (item 5).
            Some(json!({ "display_name": "Taken over" })),
        ),
        ("put", "/v1/users/{user_id}/memberships") => {
            // A foreign user, and an own user with foreign units in the body.
            let mut plans = under("/v1/users", "PUT", "/memberships", Some(json!([])));
            let own_user = own.users[0].id;
            plans.extend(foreign_memberships().into_iter().map(|memberships| {
                Plan::foreign(
                    "PUT",
                    format!("/v1/users/{own_user}/memberships"),
                    Some(memberships),
                )
            }));
            plans
        }
        ("post", "/v1/users/{user_id}/deactivate") => {
            under("/v1/users", "POST", "/deactivate", None)
        }
        ("post", "/v1/users/{user_id}/reactivate") => {
            under("/v1/users", "POST", "/reactivate", None)
        }
        ("delete", "/v1/users/{user_id}/calendar-connection") => {
            under("/v1/users", "DELETE", "/calendar-connection", None)
        }
        // A portal link for an address the other organization does not have: `202`, nothing of
        // it changes. (A link for one of its candidates would rightly be stored there.)
        ("post", "/v1/portal/links") => vec![Plan::own(
            "POST",
            "/v1/portal/links",
            Some(json!({ "organization_slug": target.slug, "email": email })),
        )],
        ("post", "/v1/portal/application-confirmations") => vec![Plan::own(
            "POST",
            "/v1/portal/application-confirmations",
            Some(json!({ "token": UNKNOWN_TOKEN })),
        )],
        // A staff session is not an applicant session: `401`, whatever the ID.
        ("get", "/v1/portal/application-submissions") => {
            vec![Plan::own("GET", "/v1/portal/application-submissions", None)]
        }
        ("post", "/v1/portal/application-submissions/{submission_id}/confirmation") => {
            foreign_ids(target)
                .into_iter()
                .map(|id| {
                    Plan::own(
                        "POST",
                        format!("/v1/portal/application-submissions/{id}/confirmation"),
                        None,
                    )
                })
                .collect()
        }
        ("post", "/v1/portal/sessions") => vec![Plan::own(
            "POST",
            "/v1/portal/sessions",
            Some(json!({ "token": UNKNOWN_TOKEN })),
        )],
        // The sign-in by code is public: a request for a number of the other organization
        // answers the same `202` and stores nothing there, and an unknown token or code is `422`.
        // Multipart, which a plan cannot send: the fast_apply_apply tests cover another
        // organization's job under this slug.
        ("post", "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications") => {
            vec![Plan::own(
                "POST",
                format!(
                    "/v1/public/organizations/{}/jobs/{}/applications",
                    target.slug, target.open_job.id
                ),
                None,
            )]
        }
        ("post", "/v1/public/organizations/{organization_slug}/application-codes") => {
            vec![Plan::own(
                "POST",
                format!("/v1/public/organizations/{}/application-codes", target.slug),
                Some(json!({ "confirmation_token": UNKNOWN_TOKEN })),
            )]
        }
        ("post", "/v1/portal/codes") => vec![Plan::own(
            "POST",
            "/v1/portal/codes",
            Some(json!({ "organization_slug": target.slug, "phone": "+14155550123" })),
        )],
        ("post", "/v1/portal/codes/verify") => vec![Plan::own(
            "POST",
            "/v1/portal/codes/verify",
            Some(json!({ "challenge_token": UNKNOWN_TOKEN, "code": "000000" })),
        )],
        ("post", "/v1/portal/codes/recover") => vec![Plan::own(
            "POST",
            "/v1/portal/codes/recover",
            Some(json!({ "handle": UNKNOWN_TOKEN, "code": "000000" })),
        )],
        ("post", "/v1/portal/codes/select") => vec![Plan::own(
            "POST",
            "/v1/portal/codes/select",
            Some(json!({ "selection_token": UNKNOWN_TOKEN })),
        )],
        ("get", "/v1/portal/capabilities") => vec![Plan::own(
            "GET",
            format!("/v1/portal/capabilities?organization_slug={}", target.slug),
            None,
        )],
        ("delete", "/v1/portal/sessions/current") => {
            vec![Plan::own("DELETE", "/v1/portal/sessions/current", None)]
        }
        // A staff session is not a link token: `401`, whatever the link.
        ("get", "/v1/scheduling/current") => {
            vec![Plan::own("GET", "/v1/scheduling/current", None)]
        }
        ("get", "/v1/scheduling/current/slots") => vec![Plan::own(
            "GET",
            "/v1/scheduling/current/slots?from=2026-03-02T00:00:00Z&to=2026-03-03T00:00:00Z",
            None,
        )],
        ("get", "/v1/scheduling/current/calendar.ics") => {
            vec![Plan::own(
                "GET",
                "/v1/scheduling/current/calendar.ics",
                None,
            )]
        }
        ("post", "/v1/scheduling/current/book") => vec![Plan::own(
            "POST",
            "/v1/scheduling/current/book",
            Some(
                json!({ "starts_at": "2026-03-02T10:00:00Z", "time_zone": "Etc/UTC",
                "reminder_channel": "email" }),
            ),
        )],
        ("post", "/v1/scheduling/current/reschedule" | "/v1/scheduling/current/cancel") => {
            vec![Plan::own(
                "POST",
                path,
                Some(json!({ "booking_id": target.scheduled_event })),
            )]
        }
        // A person's own interviews: the session is the only input.
        ("get", "/v1/me/interviews") => vec![Plan::own("GET", "/v1/me/interviews", None)],
        // A staff session is not a link token: `400`, whatever the offer.
        ("get", "/v1/offers/current") => {
            vec![Plan::own("GET", "/v1/offers/current", None)]
        }
        ("get", "/v1/screening/current") => {
            vec![Plan::own("GET", "/v1/screening/current", None)]
        }
        ("post", "/v1/assessments/current/submit") => vec![Plan::own(
            "POST",
            "/v1/assessments/current/submit",
            Some(json!({})),
        )],
        ("put", "/v1/assessments/current/answers/{item_id}") => vec![Plan::own(
            "PUT",
            "/v1/assessments/current/answers/b01",
            Some(json!({})),
        )],
        ("post", "/v1/assessments/current/start") => vec![Plan::own(
            "POST",
            "/v1/assessments/current/start",
            Some(json!({})),
        )],
        ("get", "/v1/assessments/current" | "/v1/assessments/current/submit-status") => {
            vec![Plan::own("GET", path, None)]
        }
        ("post", "/v1/offers/current/accept") => vec![Plan::own(
            "POST",
            "/v1/offers/current/accept",
            Some(json!({
                "signature_name": "Nobody", "letter_sha256": "x", "disclosure_version": 1,
                "disclosure_sha256": "x", "agree_to_electronic_signature": true,
            })),
        )],
        ("post", "/v1/offers/current/decline") => vec![Plan::own(
            "POST",
            "/v1/offers/current/decline",
            Some(json!({ "reason": "other" })),
        )],
        // A staff session is not a portal session: `401`, whatever the IDs.
        ("get", "/v1/portal/me") => vec![Plan::own("GET", "/v1/portal/me", None)],
        ("get", "/v1/portal/ai-evaluations") => {
            vec![Plan::own("GET", "/v1/portal/ai-evaluations", None)]
        }
        ("get", "/v1/portal/applications") => {
            vec![Plan::own("GET", "/v1/portal/applications", None)]
        }
        ("put", "/v1/portal/consents/{purpose}") => vec![Plan::own(
            "PUT",
            "/v1/portal/consents/ai_scoring",
            Some(json!({ "action": "grant", "notice_version": 1, "notice_sha256": "x" })),
        )],
        ("get", "/v1/portal/consents/receipts/{consent_id}") => foreign_ids(target)
            .into_iter()
            .map(|id| Plan::own("GET", format!("/v1/portal/consents/receipts/{id}"), None))
            .collect(),
        // The dashboards cover the caller's units: another organization's unit or job is
        // `404`, and a dashboard of the whole organization holds no other organization's ID.
        ("get", "/v1/analytics/dashboards/{dashboard}") => {
            let unit = target.units[0].id;
            let job = target.pipeline.job_id;
            let mut plans = vec![
                Plan::own("GET", "/v1/analytics/dashboards/executive", None),
                Plan::own("GET", "/v1/analytics/dashboards/jobs_funnel", None),
                Plan::own("GET", "/v1/analytics/dashboards/talent_privacy", None),
                Plan::own("GET", "/v1/analytics/dashboards/sourcing", None),
                Plan::own("GET", "/v1/analytics/dashboards/interviews", None),
                Plan::own("GET", "/v1/analytics/dashboards/offers", None),
                Plan::foreign(
                    "GET",
                    format!("/v1/analytics/dashboards/interviews?business_unit_id={unit}"),
                    None,
                ),
                Plan::foreign(
                    "GET",
                    format!("/v1/analytics/dashboards/offers?business_unit_id={unit}"),
                    None,
                ),
                Plan::foreign(
                    "GET",
                    format!("/v1/analytics/dashboards/executive?business_unit_id={unit}"),
                    None,
                ),
                Plan::foreign(
                    "GET",
                    format!(
                        "/v1/analytics/dashboards/jobs_funnel?job_id={job}&business_unit_id={unit}"
                    ),
                    None,
                ),
            ];
            // The job alone, so the unit does not answer for it.
            if reads_analytics(own, caller) {
                plans.push(Plan::foreign(
                    "GET",
                    format!("/v1/analytics/dashboards/jobs_funnel?job_id={job}"),
                    None,
                ));
            }
            plans
        }
        ("get", "/v1/analytics/drilldown") => {
            let job = target.pipeline.job_id;
            let unit = target.units[0].id;
            let query = "dashboard=executive&widget=funnel&bar=applied";
            let mut plans = vec![
                Plan::own("GET", format!("/v1/analytics/drilldown?{query}"), None),
                Plan::own(
                    "GET",
                    "/v1/analytics/drilldown?dashboard=offers&widget=offer_funnel&bar=created",
                    None,
                ),
                Plan::foreign(
                    "GET",
                    format!(
                        "/v1/analytics/drilldown?dashboard=offers&widget=offer_funnel\
                         &bar=created&business_unit_id={unit}"
                    ),
                    None,
                ),
                Plan::foreign(
                    "GET",
                    format!("/v1/analytics/drilldown?{query}&business_unit_id={unit}"),
                    None,
                ),
            ];
            if reads_analytics(own, caller) {
                plans.push(Plan::foreign(
                    "GET",
                    format!(
                        "/v1/analytics/drilldown?dashboard=jobs_funnel&widget=funnel\
                         &bar=applied&job_id={job}"
                    ),
                    None,
                ));
            }
            plans
        }
        // The trail of the caller's organization only, also when filtered on another's IDs.
        ("get", "/v1/audit-logs") => {
            let mut plans = vec![Plan::own("GET", "/v1/audit-logs", None)];
            plans.extend(target.candidates.iter().take(1).map(|c| {
                Plan::own(
                    "GET",
                    format!("/v1/audit-logs?subject_kind=candidate&subject_id={}", c.id),
                    None,
                )
            }));
            plans
        }
        // The caller's own AI audit log only, also when filtered on another's IDs.
        ("get", "/v1/ai-audit-logs") => {
            let mut plans = vec![Plan::own("GET", "/v1/ai-audit-logs", None)];
            plans.extend(target.candidates.iter().take(1).map(|c| {
                Plan::own(
                    "GET",
                    format!(
                        "/v1/ai-audit-logs?candidate_id={}&business_unit_id={}",
                        c.id, c.unit
                    ),
                    None,
                )
            }));
            plans
        }
        // The caller's own chain: the operation takes no ID.
        ("post", "/v1/ai-audit-logs/verify") => {
            vec![Plan::own("POST", "/v1/ai-audit-logs/verify", None)]
        }
        // Jobs' screening questions (async screening spec §7.4): read, and replaced with a set that
        // passes the guardrail, for the foreign job IDs of every kind.
        (
            "get" | "put",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions",
        ) => {
            let (verb, body) = if method == "get" {
                ("GET", None)
            } else {
                (
                    "PUT",
                    Some(json!({ "questions": [{
                    "text": "Why this role?",
                    "criteria": [{ "text": "Gives a reason" }],
                }] })),
                )
            };
            let mut plans = per_job(verb, "/screening-questions", body.clone());
            // The open job always exists and has a question set, even when the generated
            // list of jobs is empty. Supply its actual foreign business unit as well.
            plans.push(Plan::foreign(
                verb,
                format!(
                    "/v1/business-units/{}/jobs/{}/screening-questions",
                    target.open_job.unit, target.open_job.id
                ),
                body,
            ));
            plans
        }
        // The match settings and the ranked list (resume matching spec §§7.5, 7.6) of the foreign
        // job IDs of every kind.
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings") => {
            per_job("GET", "/match-settings", None)
        }
        ("put", "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings") => per_job(
            "PUT",
            "/match-settings",
            Some(json!({
                "weights": { "overall_skill": 50, "recent_skill": 30, "seniority": 20 },
                "recency_window_months": 24, "seniority_level": null,
            })),
        ),
        ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking") => {
            per_job("GET", "/ranking", None)
        }
        // Screening sessions (spec §7.5): foreign units, and under a unit where the caller holds
        // the permission, the other organization's application or session.
        (
            "get",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/screening/channels",
        )
        | (
            "get" | "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
        )
        | (
            "get",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/messages/{message_id}/audio",
        )
        | ("get", "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}")
        | (
            "post",
            "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel"
            | "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient",
        ) => screening_plans(method, path, own, caller, target),
        // Messaging accounts (async screening spec §7.3): the list and the creation take no ID
        // of another organization (the creation also names the other organization's SMS account,
        // which is refused and changes nothing there); the others are called with every foreign
        // ID and with the other organization's account.
        ("get", "/v1/messaging/accounts") => vec![Plan::own("GET", "/v1/messaging/accounts", None)],
        ("post", "/v1/messaging/accounts") => vec![
            // Refused for its missing app secret. The creations that succeed are the tenant
            // switch steps, one per organization (at most one active account per kind).
            Plan::own(
                "POST",
                "/v1/messaging/accounts",
                Some(json!({
                    "kind": "whatsapp",
                    "display_name": format!("Isolation {n}"),
                    "sender_id": format!("1{n}"),
                    "provider_account_id": format!("2{n}"),
                    "access_secret": format!("isolation-token-{n}"),
                })),
            ),
            Plan::own(
                "POST",
                "/v1/messaging/accounts",
                Some(json!({
                    "kind": "sms",
                    "display_name": "Taken over",
                    "sender_id": "+15551230001",
                    "provider_account_id": format!("AC{}", target.id.as_uuid().simple()),
                    "access_secret": "taken-over",
                })),
            ),
        ],
        ("patch", "/v1/messaging/accounts/{account_id}") => {
            let mut plans: Vec<Plan> = foreign_ids(target)
                .into_iter()
                .chain([target.account.to_string()])
                .map(|id| {
                    Plan::foreign(
                        "PATCH",
                        format!("/v1/messaging/accounts/{id}"),
                        Some(json!({ "display_name": "Taken Over" })),
                    )
                })
                .collect();
            // Moving the caller's own account onto the other organization's provider account
            // is refused and changes nothing there.
            plans.extend(own_account(own).map(|id| {
                Plan::own(
                    "PATCH",
                    format!("/v1/messaging/accounts/{id}"),
                    Some(json!({
                        "provider_account_id": format!("AC{}", target.id.as_uuid().simple()),
                    })),
                )
            }));
            plans
        }
        ("post", "/v1/messaging/accounts/{account_id}/disable") => foreign_ids(target)
            .into_iter()
            .chain([target.account.to_string()])
            .map(|id| Plan::foreign("POST", format!("/v1/messaging/accounts/{id}/disable"), None))
            .collect(),
        // Enterprise only: this build answers `403 enterprise-feature` before it reads anything,
        // so it changes no row. The Enterprise tests call it with the other organization's unit.
        ("post", "/v1/compliance-exports") => vec![Plan::own(
            "POST",
            "/v1/compliance-exports",
            Some(json!({
                "pack": "dpo",
                "from": "2026-01-01T00:00:00Z",
                "to": "2026-02-01T00:00:00Z",
            })),
        )],
        // The caller's own organization's configuration: these operations take no ID.
        ("get", "/v1/llm-credentials") => vec![Plan::own("GET", "/v1/llm-credentials", None)],
        ("put", "/v1/llm-credentials") => vec![
            Plan::own(
                "PUT",
                "/v1/llm-credentials",
                Some(json!({
                    "provider": "anthropic",
                    "model": format!("model-{n}"),
                    "api_key": format!("sk-isolation-{n}"),
                })),
            ),
            // Keeps the stored key.
            Plan::own(
                "PUT",
                "/v1/llm-credentials",
                Some(json!({ "provider": "openai-compatible", "model": format!("kept-{n}") })),
            ),
        ],
        ("delete", "/v1/llm-credentials") => {
            vec![Plan::own("DELETE", "/v1/llm-credentials", None)]
        }
        _ => return None,
    };
    Some(plans)
}

fn screening_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Vec<Plan> {
    use ats_core::auth::permissions::{Permissions, UnitPermission};

    let verb = if method == "get" { "GET" } else { "POST" };
    let permission = if path.ends_with("/confirm-recipient") {
        UnitPermission::ScreeningManage
    } else if method == "get" && !path.ends_with("/channels") {
        UnitPermission::ScreeningRead
    } else {
        UnitPermission::ApplicationsManage
    };
    let body = if path.ends_with("/confirm-recipient") {
        Some(json!({ "confirmation": true }))
    } else if method == "post" && path.ends_with("/screening-sessions") {
        Some(json!({ "channel": "email" }))
    } else {
        None
    };
    let path = path
        .replace(
            "{application_id}",
            &target.pipeline.application_id.to_string(),
        )
        .replace("{session_id}", &target.screening_session.to_string())
        .replace("{message_id}", &target.screening_message.to_string());
    let under = |unit: &str| path.replace("{business_unit_id}", unit);
    let mut plans: Vec<Plan> = foreign_ids(target)
        .into_iter()
        .map(|id| Plan::foreign(verb, under(&id), body.clone()))
        .collect();
    let unit = own.units[0].id;
    if Permissions::for_user(caller.role, &caller.memberships).has_in(unit, permission) {
        plans.push(Plan::foreign(verb, under(&unit.to_string()), body));
    }
    plans
}

/// The export and review operations with a staff session. A separate request property also
/// addresses existing foreign review requests and evaluations.
fn privacy_request_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Option<Vec<Plan>> {
    let foreign_unit = target.units[0].id;
    let foreign_id = target
        .candidates
        .first()
        .map_or(target.id.as_uuid(), |candidate| candidate.id.as_uuid());
    Some(match (method, path) {
        ("get", "/v1/portal/export") => vec![Plan::own("GET", path, None)],
        ("post", "/v1/portal/requests") => vec![Plan::own("POST", path, None)],
        ("get", "/v1/portal/requests/{id}") => vec![Plan::own(
            "GET",
            format!("/v1/portal/requests/{foreign_id}"),
            None,
        )],
        ("post", "/v1/portal/requests/{id}/confirm") => vec![Plan::own(
            "POST",
            format!("/v1/portal/requests/{foreign_id}/confirm"),
            Some(json!({ "confirm": true })),
        )],
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export") => {
            let mut plans = vec![Plan::foreign(
                "POST",
                format!("/v1/business-units/{foreign_unit}/candidates/{foreign_id}/export"),
                None,
            )];
            if let Some(unit) = readable_unit(own, caller) {
                plans.push(Plan::foreign(
                    "POST",
                    format!("/v1/business-units/{unit}/candidates/{foreign_id}/export"),
                    None,
                ));
            }
            plans
        }
        ("get", "/v1/business-units/{business_unit_id}/privacy-requests") => vec![Plan::foreign(
            "GET",
            format!("/v1/business-units/{foreign_unit}/privacy-requests"),
            None,
        )],
        ("post", "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve") => {
            vec![Plan::foreign(
                "POST",
                format!("/v1/business-units/{foreign_unit}/privacy-requests/{foreign_id}/resolve"),
                Some(json!({ "resolution": "confirmed", "response": "Reviewed." })),
            )]
        }
        ("post", "/v1/business-units/{business_unit_id}/privacy-requests/{id}/identity-check") => {
            vec![Plan::foreign(
                "POST",
                format!(
                    "/v1/business-units/{foreign_unit}/privacy-requests/{foreign_id}/identity-check"
                ),
                Some(json!({ "identity_checked": true })),
            )]
        }
        ("get", "/v1/privacy-requests") => vec![Plan::own(
            "GET",
            format!("/v1/privacy-requests?business_unit_id={foreign_unit}"),
            None,
        )],
        _ => return None,
    })
}

/// The requests a portal session makes for one portal operation, or `None` for an operation
/// outside `/v1/portal/`. `foreign_consent` is a ledger row of the target organization's
/// candidate; `notice` is the caller's current `ai_scoring` notice (`version`, `sha256`).
fn portal_plans(
    method: &str,
    path: &str,
    target: &Tenant,
    foreign_consent: Option<ats_core::ids::ConsentId>,
    notice: &(u64, String),
    n: u32,
) -> Option<Vec<Plan>> {
    if let Some(plans) = portal_privacy_request_plans(method, path, target) {
        return Some(plans);
    }
    if let Some(plans) = portal_erasure_plans(method, path) {
        return Some(plans);
    }
    let email = format!("portal-{n}-{}@example.com", uuid::Uuid::new_v4().simple());
    let plans = match (method, path) {
        // A link for an address the other organization does not have: `202`, nothing changes.
        ("post", "/v1/portal/links") => vec![Plan::own(
            "POST",
            "/v1/portal/links",
            Some(json!({ "organization_slug": target.slug, "email": email })),
        )],
        ("post", "/v1/portal/application-confirmations") => vec![Plan::own(
            "POST",
            "/v1/portal/application-confirmations",
            Some(json!({ "token": UNKNOWN_TOKEN })),
        )],
        ("get", "/v1/portal/application-submissions") => {
            vec![Plan::own("GET", "/v1/portal/application-submissions", None)]
        }
        ("post", "/v1/portal/application-submissions/{submission_id}/confirmation") => {
            foreign_ids(target)
                .into_iter()
                .map(|id| {
                    Plan::foreign(
                        "POST",
                        format!("/v1/portal/application-submissions/{id}/confirmation"),
                        None,
                    )
                })
                .collect()
        }
        ("post", "/v1/portal/sessions") => vec![Plan::own(
            "POST",
            "/v1/portal/sessions",
            Some(json!({ "token": UNKNOWN_TOKEN })),
        )],
        // The sign-in by code is public: a request for a number of the other organization
        // answers the same `202` and stores nothing there, and an unknown token or code is `422`.
        ("post", "/v1/portal/codes") => vec![Plan::own(
            "POST",
            "/v1/portal/codes",
            Some(json!({ "organization_slug": target.slug, "phone": "+14155550123" })),
        )],
        ("post", "/v1/portal/codes/verify") => vec![Plan::own(
            "POST",
            "/v1/portal/codes/verify",
            Some(json!({ "challenge_token": UNKNOWN_TOKEN, "code": "000000" })),
        )],
        ("post", "/v1/portal/codes/recover") => vec![Plan::own(
            "POST",
            "/v1/portal/codes/recover",
            Some(json!({ "handle": UNKNOWN_TOKEN, "code": "000000" })),
        )],
        ("post", "/v1/portal/codes/select") => vec![Plan::own(
            "POST",
            "/v1/portal/codes/select",
            Some(json!({ "selection_token": UNKNOWN_TOKEN })),
        )],
        ("get", "/v1/portal/capabilities") => vec![Plan::own(
            "GET",
            format!("/v1/portal/capabilities?organization_slug={}", target.slug),
            None,
        )],
        ("delete", "/v1/portal/sessions/current") => {
            vec![Plan::own("DELETE", "/v1/portal/sessions/current", None)]
        }
        ("get", "/v1/portal/me") => vec![Plan::own("GET", "/v1/portal/me", None)],
        ("get", "/v1/portal/ai-evaluations") => {
            vec![Plan::own("GET", "/v1/portal/ai-evaluations", None)]
        }
        ("get", "/v1/portal/applications") => {
            vec![Plan::own("GET", "/v1/portal/applications", None)]
        }
        // A grant, a withdrawal, and a stale notice: only the caller's ledger changes.
        ("put", "/v1/portal/consents/{purpose}") => ["grant", "withdraw"]
            .into_iter()
            .map(|action| {
                Plan::own(
                    "PUT",
                    "/v1/portal/consents/ai_scoring",
                    Some(json!({
                        "action": action,
                        "notice_version": notice.0,
                        "notice_sha256": notice.1,
                    })),
                )
            })
            .chain([Plan::own(
                "PUT",
                "/v1/portal/consents/talent_pool",
                Some(json!({ "action": "grant", "notice_version": 1, "notice_sha256": "x" })),
            )])
            .collect(),
        // The other organization's ledger row, and every other ID of it, as the receipt.
        ("get", "/v1/portal/consents/receipts/{consent_id}") => foreign_consent
            .map(|id| id.to_string())
            .into_iter()
            .chain(foreign_ids(target))
            .map(|id| Plan::foreign("GET", format!("/v1/portal/consents/receipts/{id}"), None))
            .collect(),
        _ => return None,
    };
    Some(plans)
}

fn portal_privacy_request_plans(method: &str, path: &str, target: &Tenant) -> Option<Vec<Plan>> {
    Some(match (method, path) {
        ("get", "/v1/portal/export") => vec![Plan::own("GET", path, None)],
        ("post", "/v1/portal/requests") => vec![Plan::own(
            "POST",
            path,
            Some(json!({ "kind": "dispute", "message": "Please check my data." })),
        )],
        ("get", "/v1/portal/requests/{id}") => vec![Plan::foreign(
            "GET",
            format!("/v1/portal/requests/{}", target.id),
            None,
        )],
        ("post", "/v1/portal/requests/{id}/confirm") => vec![Plan::foreign(
            "POST",
            format!("/v1/portal/requests/{}/confirm", target.id),
            Some(json!({ "confirm": true })),
        )],
        _ => return None,
    })
}

/// The erasure operations (ATS-002 S7) with a staff session: the other organization's candidate,
/// under its unit and under a unit the caller can read, is `404` and changes nothing. The portal
/// erasure needs a portal session (`401`).
fn erasure_plans(
    method: &str,
    path: &str,
    own: &Tenant,
    caller: &User,
    target: &Tenant,
) -> Option<Vec<Plan>> {
    let foreign_unit = target.units[0].id;
    let foreign_id = target
        .candidates
        .first()
        .map_or(target.id.as_uuid(), |candidate| candidate.id.as_uuid());
    let confirm = Some(json!({ "confirm": true }));
    Some(match (method, path) {
        ("post", "/v1/portal/erasure") => vec![Plan::own("POST", path, confirm)],
        ("post", "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure") => {
            let mut plans = vec![Plan::foreign(
                "POST",
                format!("/v1/business-units/{foreign_unit}/candidates/{foreign_id}/erasure"),
                confirm.clone(),
            )];
            if let Some(unit) = readable_unit(own, caller) {
                plans.push(Plan::foreign(
                    "POST",
                    format!("/v1/business-units/{unit}/candidates/{foreign_id}/erasure"),
                    confirm,
                ));
            }
            plans
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/recovery-code",
        ) => {
            let statement = Some(json!({
                "received_via": "phone_call", "received_on": "2026-11-30",
                "identity_checked": true, "phone_checked": true, "phone_revision": 0,
            }));
            let mut plans = vec![Plan::foreign(
                "POST",
                format!("/v1/business-units/{foreign_unit}/candidates/{foreign_id}/recovery-code"),
                statement.clone(),
            )];
            if let Some(unit) = readable_unit(own, caller) {
                plans.push(Plan::foreign(
                    "POST",
                    format!("/v1/business-units/{unit}/candidates/{foreign_id}/recovery-code"),
                    statement,
                ));
            }
            plans
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/phone-enrollment",
        ) => {
            let statement = Some(json!({
                "received_via": "in_person", "received_on": "2026-11-30",
                "identity_checked": true, "phone_checked": true, "phone_revision": 0,
            }));
            let mut plans = vec![Plan::foreign(
                "POST",
                format!(
                    "/v1/business-units/{foreign_unit}/candidates/{foreign_id}/phone-enrollment"
                ),
                statement.clone(),
            )];
            if let Some(unit) = readable_unit(own, caller) {
                plans.push(Plan::foreign(
                    "POST",
                    format!("/v1/business-units/{unit}/candidates/{foreign_id}/phone-enrollment"),
                    statement,
                ));
            }
            plans
        }
        (
            "post",
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-requests",
        ) => {
            let statement = Some(json!({
                "kind": "export", "received_via": "letter", "received_on": "2026-11-30",
                "identity_checked": true,
            }));
            let mut plans = vec![Plan::foreign(
                "POST",
                format!(
                    "/v1/business-units/{foreign_unit}/candidates/{foreign_id}/privacy-requests"
                ),
                statement.clone(),
            )];
            if let Some(unit) = readable_unit(own, caller) {
                plans.push(Plan::foreign(
                    "POST",
                    format!("/v1/business-units/{unit}/candidates/{foreign_id}/privacy-requests"),
                    statement,
                ));
            }
            plans
        }
        _ => return None,
    })
}

/// The portal erasure with a portal session, unconfirmed (`422`): a confirmed one would end the
/// session that the later portal operations of the case use. Erasure through the portal is
/// covered by its own tests.
fn portal_erasure_plans(method: &str, path: &str) -> Option<Vec<Plan>> {
    Some(match (method, path) {
        ("post", "/v1/portal/erasure") => {
            vec![Plan::own("POST", path, Some(json!({ "confirm": false })))]
        }
        _ => return None,
    })
}

/// Every documented `(method, path)` registered on the router.
pub(super) fn documented_operations() -> Vec<(&'static str, String)> {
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

/// A distinct client address per request, so login throttling never answers instead.
pub(super) fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("172.16.{}.{}", (n >> 8) & 255, n & 255)
}

/// A digest of every tenant table: per (table, organization), an MD5 of its rows.
pub(super) type Digest = std::collections::BTreeMap<(String, uuid::Uuid), String>;

/// No row of an organization other than `own` changed, and none of them gained rows in a
/// table where it had none.
pub(super) fn assert_others_unchanged(before: &Digest, after: &Digest, own: &Tenant, what: &str) {
    for (key, digest) in before {
        if key.1 != own.id.as_uuid() {
            assert_eq!(after.get(key), Some(digest), "{key:?} changed: {what}");
        }
    }
    for key in after.keys() {
        if key.1 != own.id.as_uuid() {
            assert!(before.contains_key(key), "{key:?} gained rows: {what}");
        }
    }
}

/// The response text without the `instance` member, which echoes the request path.
fn without_instance(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(mut map)) => {
            map.remove("instance");
            Value::Object(map).to_string()
        }
        _ => text.to_owned(),
    }
}

#[tokio::test]
async fn populated_foreign_interviews_are_invisible_and_unchanged() {
    let app = AuthApp::new().await;
    let spec = TenantSpec {
        units: vec![world::UnitSpec {
            archived: false,
            external: false,
        }],
        users: vec![world::UserSpec {
            role: ats_core::auth::OrgRole::Owner,
            memberships: vec![],
        }],
        invitations: vec![],
        reset_token: false,
        candidates: vec![],
        jobs: vec![],
    };
    let own = world::create(&app.pool, &spec).await;
    let mut target = world::create(&app.pool, &spec).await;
    seed_recorded_interviews(&app.pool, &mut target).await;
    let digest = TenantDigest::new(&app.pool).await;
    let before = digest.read(&app.pool).await;
    for table in [
        "interviews",
        "interview_transcript_segments",
        "interview_pending_uploads",
        "interview_attempts",
        "interview_turns",
    ] {
        assert!(before.contains_key(&(table.to_string(), target.id.as_uuid())));
    }
    let caller = &own.users[0];
    let token = common::session_for(&app.pool, own.id, caller.id).await;
    for (method, path) in documented_operations()
        .into_iter()
        .filter(|(_, path)| path.contains("recorded-interviews/{interview_id}"))
    {
        let plan = recorded_interview_plans(method, &path, &own, caller, &target)
            .unwrap()
            .into_iter()
            .find(|plan| plan.uri.contains(&own.units[0].id.to_string()) && plan.foreign)
            .unwrap();
        assert!(plan.uri.contains(&target.recorded_interview.to_string()));
        let response = common::call(&app.router, plan.method, &plan.uri, &token, None).await;
        assert_eq!(response.status, 404, "{} {}", plan.method, plan.uri);
    }
    assert_others_unchanged(
        &before,
        &digest.read(&app.pool).await,
        &own,
        "foreign recorded interviews",
    );
}

async fn seed_recorded_interviews(pool: &sqlx::PgPool, tenant: &mut Tenant) {
    use ats_core::country_packs::{NoticeLocale, Purpose};
    use ats_core::ids::{ApplicationId, ConsentId, PipelineStageId};
    use ats_core::interviews::{SpeakerRole, recording, transcripts, webvtt};
    use ats_core::privacy::consents::{
        ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity,
    };
    let org = tenant.id;
    let unit = tenant.units[0].id;
    let user = tenant.users[0].id;
    let pipeline = &tenant.pipeline;
    let now = common::start_time();
    let mut tx = ats_core::testing::tenant_tx(pool, org).await;
    ats_core::repo::privacy_consents::append(
        &mut tx,
        &ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: pipeline.candidate_id,
            purpose: Purpose::InterviewRecording,
            action: ConsentAction::Granted,
            notice: NoticeIdentity {
                pack: "us".into(),
                version: 1,
                locale: NoticeLocale::EnUs,
                sha256: "a".repeat(64),
            },
            source: ConsentSource::Portal,
            evidence_message_id: Some("consent@example.test".into()),
            expires_at: None,
            occurred_at: now,
        },
    )
    .await
    .unwrap();
    let access = transcripts::Access {
        unit,
        user,
        read: true,
        manage: true,
    };
    let upload = transcripts::Upload {
        application: ApplicationId::from_uuid(pipeline.application_id),
        stage: PipelineStageId::from_uuid(pipeline.interview_stage_id),
        interviewer: user,
        cues: webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: Private response\n")
            .unwrap(),
    };
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    tenant.recorded_interview = id.as_uuid();
    transcripts::set_roles(
        &mut tx,
        access,
        id,
        &[("Alex", SpeakerRole::Candidate)],
        &|| now,
    )
    .await
    .unwrap();
    let _pending = recording::reserve(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    // S1 has no room writer yet. Seed the two room tables through their actual foreign keys.
    let room = uuid::Uuid::new_v4();
    let attempt = uuid::Uuid::new_v4();
    ats_core::testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO interviews (id, organization_id, business_unit_id, job_id, application_id,
            candidate_id, stage_id, kind, status, locale, created_by, question_count, created_at)
         SELECT '{room}', organization_id, business_unit_id, job_id, application_id, candidate_id,
            stage_id, 'ai_autonomous_voice', 'in_progress', locale, created_by, 3, created_at
         FROM interviews WHERE organization_id = '{org}' AND id = '{id}'"
        ),
    )
    .await;
    ats_core::testing::execute_plain(&mut tx, &format!(
        "INSERT INTO interview_attempts (id, organization_id, business_unit_id, interview_id, mode, number, status, started_at, deadline_at)
         VALUES ('{attempt}', '{org}', '{unit}', '{room}', 'official', 1, 'in_progress', now(), now() + interval '1 hour')"
    )).await;
    ats_core::testing::execute_plain(&mut tx, &format!(
        "INSERT INTO interview_turns (id, organization_id, business_unit_id, attempt_id, seq, kind, question_id, text, start_ms, end_ms, created_at)
         VALUES (gen_random_uuid(), '{org}', '{unit}', '{attempt}', 1, 'question', 'one', 'Private question', 0, 1, now())"
    )).await;
    tx.commit().await.unwrap();
}

async fn run_case(
    app: &AuthApp,
    digest: &TenantDigest,
    email: &ats_core::email::RecordingEmailSender,
    case: Case,
    n: u32,
) {
    let mut tenants = Vec::new();
    for spec in &case.tenants {
        let mut tenant = world::create(&app.pool, spec).await;
        seed_recorded_interviews(&app.pool, &mut tenant).await;
        tenants.push(tenant);
    }
    for tenant in &tenants {
        store_llm_credentials(&app.pool, tenant).await;
        ats_core::testing::pipeline::insert_draft_offer(
            &app.pool,
            tenant.id,
            tenant.units[0].id,
            &tenant.pipeline,
        )
        .await;
        store_webhooks(&app.pool, tenant).await;
        seed_imports(&app.pool, tenant).await;
        seed_outreach(&app.pool, tenant).await;
        seed_assessment_template(&app.pool, tenant).await;
    }
    let mut entries = Vec::new();
    for tenant in &tenants {
        entries.push(score_first_candidate(app, tenant).await);
    }
    let (own_index, caller_index) = case.caller_indices();
    let target_index = case.target_index();
    assert_ne!(own_index, target_index);
    let own = &tenants[own_index];
    let target = &tenants[target_index];
    let caller = &own.users[caller_index];
    let others: BTreeSet<String> = tenants
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != own_index)
        .flat_map(|(_, tenant)| {
            let webhooks = webhook_ids(tenant);
            let webhooks = [webhooks.endpoint, webhooks.disposable, webhooks.delivery];
            tenant
                .ids()
                .into_iter()
                .chain(webhooks.map(|id| id.to_string()))
                .chain([
                    assessment_template_id(tenant).to_string(),
                    assessment_submission_id(tenant).to_string(),
                ])
                .chain(
                    tenant
                        .units
                        .iter()
                        .map(|unit| import_batch_id(unit.id).to_string()),
                )
        })
        .chain(
            entries
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != own_index)
                .flat_map(|(_, entry)| entry.clone()),
        )
        .collect();

    for (method, path) in documented_operations() {
        let plans = plans(method, &path, own, caller, target, n)
            .unwrap_or_else(|| panic!("no request builder for {method} {path}"));
        assert!(!plans.is_empty(), "{method} {path}");
        for plan in plans {
            let token = common::session_for(&app.pool, own.id, caller.id).await;
            let before = digest.read(&app.pool).await;
            let request = common::from_peer(
                common::session_request(plan.method, &plan.uri, Some(&token), plan.body.as_ref()),
                &next_peer(),
            );
            let response = common::send(&app.router, request).await;
            // A password reset request finishes in the background.
            app.background.idle().await;
            let after = digest.read(&app.pool).await;
            let diagnostic = if path == "/v1/api-keys" && response.status == 201 {
                "[creation response redacted]"
            } else {
                &response.text
            };
            let what = format!(
                "{} {} as {:?} with {:?}: {} {}",
                plan.method, plan.uri, caller.role, caller.memberships, response.status, diagnostic
            );

            // Without object storage configured, the file download answers `503`.
            let unavailable_storage = path == "/v1/files/{token}" && response.status == 503;
            assert!(
                response.status.as_u16() < 500 || unavailable_storage,
                "{what}"
            );
            // A caller without `users.manage` is refused before any lookup and any lock
            // (spec §7.5, ADR 0007 §1): `403`, whatever ID the request names.
            let unmanaged = caller.role == ats_core::auth::OrgRole::Member
                && KEY_TEAM_OPERATIONS.contains(&(method, path.as_str()))
                // `webhooks.manage` too: owners and admins only, checked before any lookup.
                || caller.role == ats_core::auth::OrgRole::Member
                    && path.starts_with("/v1/webhook-endpoints");
            // The MCP key routes check their permission before the lookup, too.
            let holds_own_keys = caller.role != ats_core::auth::OrgRole::Member
                || caller.memberships.iter().any(|(unit, role)| {
                    use ats_core::auth::permissions::BusinessUnitRole::{HiringManager, Recruiter};
                    matches!(role, Recruiter | HiringManager)
                        && own.units.iter().any(|u| u.id == *unit && !u.archived)
                });
            let unmanaged = unmanaged
                || (path == "/v1/me/mcp-keys/{mcp_key_id}" && !holds_own_keys)
                || (path == "/v1/mcp-keys/{mcp_key_id}"
                    && caller.role == ats_core::auth::OrgRole::Member);
            // Rediscovery checks `candidates.pii.read` before any lookup, so the other
            // organization's job under the caller's own unit answers `403` without it. A client
            // reviewer has no access to an internal unit at all and gets the `404`.
            let unmanaged = unmanaged
                || path == "/v1/business-units/{business_unit_id}/jobs/{job_id}/rediscovery"
                    && readable_unit(own, caller).is_some_and(|unit| {
                        use ats_core::auth::permissions::{
                            BusinessUnitRole, Permissions, UnitPermission,
                        };
                        plan.uri.starts_with(&format!("/v1/business-units/{unit}/"))
                            && caller.memberships.get(&unit)
                                != Some(&BusinessUnitRole::ClientReviewer)
                            && !Permissions::for_user(caller.role, &caller.memberships)
                                .has_in(unit, UnitPermission::CandidatesPiiRead)
                    });
            let outreach = path.contains("/outreach-sequences")
                || path.ends_with("/sourcing-profile")
                || path.contains("/prospects")
                || path.ends_with("/crm/import-profile");
            let unmanaged = unmanaged
                || outreach
                    && readable_unit(own, caller).is_some_and(|unit| {
                        use ats_core::auth::permissions::{
                            BusinessUnitRole, Permissions, UnitPermission,
                        };
                        let permissions = Permissions::for_user(caller.role, &caller.memberships);
                        let permission = if path.ends_with("/sourcing-profile") && method == "get" {
                            UnitPermission::CandidatesRead
                        } else if method == "get" || path.ends_with("/preview") {
                            UnitPermission::OutreachRead
                        } else {
                            UnitPermission::OutreachManage
                        };
                        plan.uri.starts_with(&format!("/v1/business-units/{unit}/"))
                            && caller.memberships.get(&unit)
                                != Some(&BusinessUnitRole::ClientReviewer)
                            && (!permissions.has_in(unit, permission)
                                || (path.ends_with("/preview")
                                    || path.ends_with("/sourcing-profile") && method == "get")
                                    && !permissions.has_in(unit, UnitPermission::CandidatesPiiRead))
                    });
            // Within a readable unit, template permissions precede the template lookup.
            let unmanaged = unmanaged
                || (path.contains("/assessment-templates/{template_id}")
                    || path.contains("/assessment-submissions/")
                    || path.ends_with("/assessments"))
                    && readable_unit(own, caller).is_some_and(|unit| {
                        use ats_core::auth::permissions::{
                            BusinessUnitRole, Permissions, UnitPermission,
                        };
                        let permission = match method {
                            "get" => UnitPermission::AssessmentsRead,
                            _ => UnitPermission::AssessmentsManage,
                        };
                        plan.uri.starts_with(&format!("/v1/business-units/{unit}/"))
                            && caller.memberships.get(&unit)
                                != Some(&BusinessUnitRole::ClientReviewer)
                            && !Permissions::for_user(caller.role, &caller.memberships)
                                .has_in(unit, permission)
                    });
            if plan.invalid_body {
                assert_eq!(response.status, 422, "{what}");
                assert_eq!(after, before, "a row changed: {what}");
            } else if plan.foreign && unmanaged {
                assert_eq!(response.status, 403, "{what}");
                assert_eq!(
                    response.json()["type"],
                    "urn:talvoro:problem:forbidden",
                    "{what}"
                );
                assert_eq!(after, before, "a row changed: {what}");
            } else if plan.foreign {
                assert_eq!(response.status, 404, "{what}");
                assert_eq!(
                    response.json()["type"],
                    "urn:talvoro:problem:not-found",
                    "{what}"
                );
                assert_eq!(after, before, "a row changed: {what}");
            } else {
                assert_others_unchanged(&before, &after, own, &what);
            }
            if plan.method == "POST" && plan.uri == "/v1/auth/sessions" {
                assert_eq!(response.status, 401, "{what}");
            }
            let text = without_instance(&response.text);
            for id in &others {
                assert!(
                    !text.contains(id.as_str()),
                    "another organization's ID {id}: {what}"
                );
            }
        }
    }
    run_key_case(app, digest, own, target, &others, n).await;
    run_portal_case(app, digest, own, target, others, n).await;
    super::switches::run_tenant_switches(
        app,
        digest,
        email,
        &tenants,
        [own_index, target_index],
        n,
    )
    .await;
    super::sso::run(app, digest, own, target).await;
}

/// Whether `(method, path)` is open to an API key principal (S8a2, S8a3): a route that
/// authenticates a session or a key, including the §7.5 operations that need `users.manage`
/// since S8a3, except `POST /v1/me/password` (a session-only write that resolves no
/// scope). Public, session-setting, and portal routes never take a key.
fn key_open(method: &str, path: &str) -> bool {
    !matches!(
        (method, path),
        ("get", "/healthz")
            | ("get", "/readyz")
            | ("get", "/openapi.json")
            | ("get", "/v1/files/{token}")
            | ("get", "/v1/export-files/interview-recording/{token}")
            | ("get", "/v1/countries")
            | ("get", "/v1/edition")
            | ("post", "/v1/webhooks/email/inbound/{adapter}")
            | ("get" | "post", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}")
            // MCP keys are managed by signed-in users only, and `/mcp` takes an MCP key or
            // a session, never an organization key.
            | ("get" | "post", "/v1/me/mcp-keys")
            | ("delete", "/v1/me/mcp-keys/{mcp_key_id}")
            | ("get", "/v1/mcp-keys")
            | ("delete", "/v1/mcp-keys/{mcp_key_id}")
            | ("post", "/mcp")
            // Gate proposals are confirmed by the person's own session.
            | ("get", "/v1/me/gate-proposals")
            | ("post", "/v1/me/gate-proposals/{proposal_id}/confirm")
            | ("delete", "/v1/me/gate-proposals/{proposal_id}")
            // The live stream accepts cookie sessions only.
            | ("get", "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline/events")
            // The owner-only Enterprise configuration cannot be exercised by a key.
            | ("get" | "put" | "delete", "/v1/sso/oidc")
            | ("get", "/v1/countries/{country_code}/privacy-profile")
            | ("get", "/v1/countries/{country_code}/job-profile")
            | ("get", "/v1/public/organizations/{organization_slug}/jobs")
            | ("get", "/v1/public/organizations/{organization_slug}/feeds/jobs.xml")
            // A person's own calendar, and the provider's redirect to their browser.
            | ("get" | "delete", "/v1/me/calendar-connection")
            | ("post", "/v1/me/calendar-connection/authorize")
            | ("get", "/v1/calendar/oauth/callback")
            // A person's own preferences.
            | ("get" | "put", "/v1/me/scheduling-preferences")
            // Referral links belong to a user: no key holds `referrals.create`.
            | ("post", "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links")
            | ("get", "/v1/business-units/{business_unit_id}/referral-links")
            | ("get", "/v1/public/organizations/{organization_slug}/career-sites")
            | ("get", "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}")
            | ("get", "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-form")
            | ("post", "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions")
            | (
                "get",
                "/v1/public/organizations/{organization_slug}/jobs/{job_id}"
            )
            | ("get", "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form")
            | ("post", "/v1/auth/sessions")
            | ("post", "/v1/auth/sso/start")
            | ("get", "/v1/auth/sso/callback")
            | ("delete", "/v1/auth/sessions/current")
            | ("post", "/v1/auth/password-reset")
            | ("post", "/v1/auth/password-reset/confirm")
            | ("post", "/v1/invitations/lookup")
            | ("post", "/v1/invitations/accept")
            | ("post", "/v1/me/password")
            // The signed-in approver's own list: a session operation.
            | ("get", "/v1/me/offer-approvals")
            | ("get", "/v1/business-units/{business_unit_id}/applications/{application_id}/scorecards")
            | ("post", "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard")
            | ("get", "/v1/business-units/{business_unit_id}/scorecard-requests")
            | ("post", "/v1/portal/links")
            | ("post", "/v1/portal/sessions")
            | ("post", "/v1/portal/application-confirmations")
            | ("get", "/v1/portal/application-submissions")
            | ("post", "/v1/portal/application-submissions/{submission_id}/confirmation")
            | ("post", "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications")
            | ("post", "/v1/public/organizations/{organization_slug}/application-codes")
            | ("post", "/v1/portal/codes")
            | ("post", "/v1/portal/codes/verify")
            | ("post", "/v1/portal/codes/recover")
            | ("post", "/v1/portal/codes/select")
            | ("get", "/v1/portal/capabilities")
            | ("delete", "/v1/portal/sessions/current")
            | ("get", "/v1/portal/me")
            | ("get", "/v1/portal/ai-evaluations")
            | ("get", "/v1/portal/applications")
            | ("put", "/v1/portal/consents/{purpose}")
            | ("get", "/v1/portal/consents/receipts/{consent_id}")
            | ("get", "/v1/portal/export")
            | ("post", "/v1/portal/requests")
            | ("get", "/v1/portal/requests/{id}")
            | ("post", "/v1/portal/requests/{id}/confirm")
            | ("post", "/v1/portal/erasure")
            // Enterprise only: the Community build refuses before any scope resolution, so no
            // pair could be counted. The Enterprise tests cover keys and foreign IDs.
            | ("post", "/v1/compliance-exports")
            // Its link token names the only offer it reads: the offer tests cover a foreign one.
            // `scheduling_links.rs` reads it with a token of each of two organizations.
            // `scheduling_booking_page.rs` covers the link's token on all six operations.
            | ("get", "/v1/scheduling/current" | "/v1/scheduling/current/slots")
            | ("get", "/v1/scheduling/current/calendar.ics")
            | (
                "post",
                "/v1/scheduling/current/book"
                    | "/v1/scheduling/current/reschedule"
                    | "/v1/scheduling/current/cancel"
            )
            // A person's own interviews: a session operation.
            | ("get", "/v1/me/interviews")
            | ("get", "/v1/offers/current")
            | ("post", "/v1/offers/current/accept")
            | ("post", "/v1/offers/current/decline")
            // Its link token names the only session it reads: `screening_page.rs` covers a
            // second organization.
            | ("get", "/v1/screening/current")
            | ("get", "/v1/assessments/current" | "/v1/assessments/current/submit-status")
            | ("post", "/v1/assessments/current/start")
            | ("put", "/v1/assessments/current/answers/{item_id}")
            | ("post", "/v1/assessments/current/submit")
    )
}

/// One key principal of `run_key_case`: its grant kind label (`None` for the foreign
/// grant, which is no §5.5 kind of the caller's organization), the presented key, and
/// the pseudo-user [`plans`] reads the caller's readable unit and roles from.
struct KeyPrincipal {
    kind: Option<&'static str>,
    presented: String,
    caller: User,
}

async fn make_key(
    app: &AuthApp,
    own: &Tenant,
    name: &str,
    grant: ats_core::auth::permissions::ApiKeyGrant,
) -> String {
    let token = ats_core::auth::api_keys::ApiKeyToken::generate();
    let presented = token.expose().to_owned();
    let mut tx = ats_core::testing::tenant_tx(&app.pool, own.id).await;
    ats_core::repo::api_keys::create(
        &mut tx,
        &ats_core::repo::api_keys::NewApiKey {
            id: ats_core::ids::ApiKeyId::new(),
            token: &token,
            name,
            grant,
            created_by: own.users[0].id,
            now: common::start_time(),
            expires_at: None,
        },
    )
    .await
    .expect("seed key principal");
    tx.commit().await.unwrap();
    presented
}

/// Sends one plan with a Bearer key and no cookie.
async fn send_as_key(app: &AuthApp, presented: &str, plan: &Plan) -> common::TestResponse {
    let mut request = common::session_request(plan.method, &plan.uri, None, plan.body.as_ref());
    request.headers_mut().insert(
        "authorization",
        axum::http::HeaderValue::from_str(&format!("Bearer {presented}")).unwrap(),
    );
    common::send(&app.router, request).await
}

/// Own-phase operations no API key can pass the permission check of (item 16): the
/// permission is one `available_to_api_keys` is false for (`api_keys.manage`,
/// `career_site.manage`, `llm_credentials.manage`, `messaging.manage`, `privacy.manage`,
/// `webhooks.manage`), so every key answers `403 forbidden` before any scope resolution. No pair of these operations is counted; their `403`
/// is asserted separately in the own phase.
const KEY_FORBIDDEN_EVERY_KEY: [(&str, &str); 30] = [
    (
        "post",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/copilot",
    ),
    (
        "get",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews",
    ),
    (
        "get",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}",
    ),
    (
        "delete",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/speakers",
    ),
    (
        "get",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/transcript",
    ),
    (
        "put",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
    ),
    (
        "delete",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
    ),
    (
        "get",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
    ),
    ("delete", "/v1/webhook-endpoints/{endpoint_id}"),
    ("get", "/v1/webhook-endpoints"),
    ("get", "/v1/webhook-endpoints/{endpoint_id}"),
    ("get", "/v1/webhook-endpoints/{endpoint_id}/deliveries"),
    ("patch", "/v1/webhook-endpoints/{endpoint_id}"),
    ("post", "/v1/webhook-endpoints"),
    (
        "post",
        "/v1/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver",
    ),
    ("post", "/v1/webhook-endpoints/{endpoint_id}/rotate-secret"),
    ("post", "/v1/webhook-endpoints/{endpoint_id}/test"),
    ("delete", "/v1/llm-credentials"),
    ("get", "/v1/api-keys"),
    ("get", "/v1/llm-credentials"),
    ("get", "/v1/messaging/accounts"),
    ("post", "/v1/ai-audit-logs/verify"),
    ("post", "/v1/messaging/accounts"),
    ("post", "/v1/privacy/application-submission-erasures"),
    ("put", "/v1/llm-credentials"),
    ("put", "/v1/privacy/code-channel"),
    ("put", "/v1/privacy/code-channel/today"),
    ("put", "/v1/privacy/confirmation-emails"),
    ("get", "/v1/career-site/inspirations"),
];

/// Own-phase operations an organization-wide key passes but a business-unit key never
/// does (item 16): they need an organization permission beyond the `organization.read`
/// a unit key holds (`business_units.manage`, `organization.manage`, `roles.read`,
/// `users.read`, `privacy.read`). The admin pair is counted on its `2xx`; the unit
/// pairs are dropped from the expected set and their `403` is asserted separately.
const KEY_ADMIN_ONLY: [(&str, &str); 19] = [
    ("delete", "/v1/invitations/{invitation_id}"),
    ("get", "/v1/ai-audit-logs"),
    ("get", "/v1/audit-logs"),
    ("get", "/v1/privacy-requests"),
    ("get", "/v1/privacy/code-channel"),
    ("get", "/v1/privacy/confirmation-emails"),
    ("get", "/v1/invitations"),
    ("get", "/v1/license"),
    ("get", "/v1/roles"),
    ("get", "/v1/users"),
    ("patch", "/v1/organization"),
    ("patch", "/v1/users/{user_id}"),
    ("post", "/v1/business-units"),
    ("post", "/v1/invitations"),
    ("post", "/v1/invitations/{invitation_id}/resend"),
    ("post", "/v1/users/{user_id}/deactivate"),
    ("post", "/v1/users/{user_id}/reactivate"),
    ("put", "/v1/users/{user_id}/memberships"),
    ("delete", "/v1/users/{user_id}/calendar-connection"),
];

/// The §7.5 operations that need `users.manage` (S8a3, item 5): an organization-wide `admin` key
/// resolves their scope and answers `404` for a foreign ID; a business unit key lacks the
/// permission, which is checked before any lock and any lookup, and answers `403`.
const KEY_TEAM_OPERATIONS: [(&str, &str); 9] = [
    ("delete", "/v1/invitations/{invitation_id}"),
    ("get", "/v1/invitations"),
    ("patch", "/v1/users/{user_id}"),
    ("post", "/v1/invitations"),
    ("post", "/v1/invitations/{invitation_id}/resend"),
    ("post", "/v1/users/{user_id}/deactivate"),
    ("post", "/v1/users/{user_id}/reactivate"),
    ("put", "/v1/users/{user_id}/memberships"),
    ("delete", "/v1/users/{user_id}/calendar-connection"),
];

/// Added to the session phase's plan numbering so the key phases create units, users
/// and jobs under names the session phase never used (item 16).
const KEY_PHASE_NUMBERING_OFFSET: u32 = 1_000_000;

/// Whether the permission check answers `403 forbidden` for `(kind, method, path)`
/// before any scope resolution, so the pair must not be counted (item 16). Declared
/// statically from the permission matrix, never from a response: the own phase asserts
/// this predicate against every `403` it sees, and the final comparison fails when an
/// expected pair has no counted case.
fn key_permission_forbidden(kind: &str, method: &str, path: &str) -> bool {
    KEY_FORBIDDEN_EVERY_KEY.contains(&(method, path))
        || (kind != "admin" && KEY_ADMIN_ONLY.contains(&(method, path)))
}

/// Calls every operation open to key principals with keys of each §5.5 grant kind
/// (ATS-001 S8a2 items 5 and 16), reusing the session plans:
/// the first foreign plan of each operation asserts `404` and no change anywhere, and
/// the first own plan of the operations without a foreign ID asserts no other
/// organization changes. A pair is counted only on a response that proves scope
/// resolution ran — the foreign plan's `404 not-found`, or an own-phase `2xx` — and
/// every expected pair must have a counted case in every case (item 16).
async fn run_key_case(
    app: &AuthApp,
    digest: &TenantDigest,
    own: &Tenant,
    target: &Tenant,
    others: &BTreeSet<String>,
    n: u32,
) {
    use std::collections::BTreeMap;

    use ats_core::auth::OrgRole;
    use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole};

    let first_unit = own.units[0].id;
    let pseudo =
        |role: OrgRole, memberships: BTreeMap<ats_core::ids::BusinessUnitId, BusinessUnitRole>| {
            User {
                id: own.users[0].id,
                email: String::new(),
                role,
                memberships,
            }
        };
    let mut principals: Vec<KeyPrincipal> = Vec::new();
    principals.push(KeyPrincipal {
        kind: Some("admin"),
        presented: make_key(
            app,
            own,
            &format!("Isolation admin key {n}"),
            ApiKeyGrant::OrganizationAdmin,
        )
        .await,
        caller: pseudo(OrgRole::Admin, BTreeMap::new()),
    });
    for (label, role) in [
        ("recruiter", BusinessUnitRole::Recruiter),
        ("hiring_manager", BusinessUnitRole::HiringManager),
        ("interviewer", BusinessUnitRole::Interviewer),
    ] {
        principals.push(KeyPrincipal {
            kind: Some(label),
            presented: make_key(
                app,
                own,
                &format!("Isolation {label} key {n}"),
                ApiKeyGrant::BusinessUnit {
                    business_unit_id: first_unit,
                    role,
                },
            )
            .await,
            caller: pseudo(OrgRole::Member, BTreeMap::from([(first_unit, role)])),
        });
    }
    // Prime each key at the fixed test clock, so recording its use writes `last_used_at`
    // once here and nothing in the phases below.
    for principal in &principals {
        let prime = Plan::own("GET", "/v1/me", None);
        let response = send_as_key(app, &principal.presented, &prime).await;
        assert_eq!(
            response.status, 200,
            "priming key {:?}: {}",
            principal.kind, response.text
        );
    }

    let operations: Vec<(&'static str, String)> = documented_operations()
        .into_iter()
        .filter(|(method, path)| key_open(method, path))
        .collect();
    assert!(!operations.is_empty());
    // The declared permission-403 pairs are own-phase operations of this set, and the
    // two declarations are disjoint (item 16).
    for (method, path) in KEY_FORBIDDEN_EVERY_KEY
        .into_iter()
        .chain(KEY_ADMIN_ONLY.iter().copied())
    {
        assert!(
            operations.iter().any(|(m, p)| *m == method && p == path),
            "declared key-forbidden operation {method} {path} is not open to keys"
        );
    }
    for pair in KEY_FORBIDDEN_EVERY_KEY {
        assert!(
            !KEY_ADMIN_ONLY.contains(&pair),
            "key-forbidden operation {pair:?} is declared twice"
        );
    }
    // The session phase may already have created `New {n}` in this organization, which
    // would answer the admin key's create with `409` instead of the counted `201`
    // (item 16 counts only a `2xx` or the foreign `404`): the key phases plan with
    // their own numbering, outside the session phase's.
    let n = n + KEY_PHASE_NUMBERING_OFFSET;
    let mut exercised: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut forbidden: BTreeSet<(String, String, String)> = BTreeSet::new();

    // Foreign phase: one foreign plan per operation and key changes no row anywhere.
    let before = digest.read(&app.pool).await;
    for principal in &principals {
        for (method, path) in &operations {
            let plans = plans(method, path, own, &principal.caller, target, n)
                .unwrap_or_else(|| panic!("no request builder for {method} {path}"));
            assert!(!plans.is_empty(), "{method} {path}");
            let Some(plan) = plans.iter().find(|plan| plan.foreign) else {
                continue;
            };
            let response = send_as_key(app, &principal.presented, plan).await;
            app.background.idle().await;
            let what = format!(
                "{} {} as key {:?}: {} {}",
                plan.method, plan.uri, principal.kind, response.status, response.text
            );
            // A business unit key lacks `users.manage`, and no key holds the permission of a
            // `KEY_FORBIDDEN_EVERY_KEY` operation: `403` before any lookup, so the pair is
            // not counted (item 16); its `403` is declared and asserted.
            let refused = KEY_FORBIDDEN_EVERY_KEY.contains(&(*method, path.as_str()))
                || principal.kind.is_some_and(|kind| {
                    kind != "admin" && KEY_TEAM_OPERATIONS.contains(&(*method, path.as_str()))
                });
            if refused {
                assert_eq!(response.status, 403, "{what}");
                assert_eq!(
                    response.json()["type"],
                    "urn:talvoro:problem:forbidden",
                    "{what}"
                );
                if let Some(kind) = principal.kind {
                    forbidden.insert((kind.to_owned(), method.to_string(), path.clone()));
                }
                continue;
            }
            assert_eq!(response.status, 404, "{what}");
            assert_eq!(
                response.json()["type"],
                "urn:talvoro:problem:not-found",
                "{what}"
            );
            let text = without_instance(&response.text);
            for id in others {
                assert!(
                    !text.contains(id.as_str()),
                    "another organization's ID {id}: {what}"
                );
            }
            if let Some(kind) = principal.kind {
                exercised.insert((kind.to_owned(), method.to_string(), path.clone()));
            }
        }
    }
    let after = digest.read(&app.pool).await;
    assert_eq!(after, before, "a foreign key request changed a row");

    // Own phase: the operations without a foreign ID change no other organization.
    let before = digest.read(&app.pool).await;
    for principal in &principals {
        for (method, path) in &operations {
            let plans = plans(method, path, own, &principal.caller, target, n)
                .unwrap_or_else(|| panic!("no request builder for {method} {path}"));
            if plans.iter().any(|plan| plan.foreign) {
                continue;
            }
            let plan = &plans[0];
            let response = send_as_key(app, &principal.presented, plan).await;
            app.background.idle().await;
            let what = format!(
                "{} {} as key {:?}: {} {}",
                plan.method, plan.uri, principal.kind, response.status, response.text
            );
            assert_ne!(
                response.status, 401,
                "a key that did not authenticate: {what}"
            );
            assert!(response.status.as_u16() < 500, "{what}");
            let text = without_instance(&response.text);
            for id in others {
                assert!(
                    !text.contains(id.as_str()),
                    "another organization's ID {id}: {what}"
                );
            }
            // Item 16: a pair counts only on a `2xx`. A permission `403` is answered
            // before any scope resolution, so it is asserted separately — against the
            // statically declared pairs — and never counted.
            if response.status.is_success() {
                if let Some(kind) = principal.kind {
                    exercised.insert((kind.to_owned(), method.to_string(), path.clone()));
                }
            } else if response.status.as_u16() == 403 {
                assert_eq!(
                    response.json()["type"],
                    "urn:talvoro:problem:forbidden",
                    "{what}"
                );
                let kind = principal.kind.unwrap_or("none");
                assert!(
                    key_permission_forbidden(kind, method, path),
                    "undeclared permission 403 answered before scope resolution: {what}"
                );
                forbidden.insert((kind.to_owned(), method.to_string(), path.clone()));
            } else {
                panic!("own-phase key request answered neither 2xx nor a permission 403: {what}");
            }
        }
    }
    let after = digest.read(&app.pool).await;
    assert_others_unchanged(&before, &after, own, "key own operations");

    // Every expected (operation, grant kind) pair was exercised by a counted case
    // (item 16): a foreign `404 not-found` or an own-phase `2xx`. The statically
    // declared permission-403 pairs are not expected and were asserted separately
    // above; the comparison fails when an expected pair has no counted case, and
    // when a declared pair did not answer `403`.
    let mut expected: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut expected_forbidden: BTreeSet<(String, String, String)> = BTreeSet::new();
    for kind in ["admin", "recruiter", "hiring_manager", "interviewer"] {
        for (method, path) in &operations {
            let pair = (kind.to_owned(), method.to_string(), path.clone());
            if key_permission_forbidden(kind, method, path) {
                expected_forbidden.insert(pair);
            } else {
                expected.insert(pair);
            }
        }
    }
    assert_eq!(
        forbidden, expected_forbidden,
        "permission-403 operation x grant pairs"
    );
    assert_eq!(exercised, expected, "unexercised operation x grant pairs");
}

/// Signs a candidate of `own` in to the privacy portal and calls every portal operation with the
/// IDs of `target` (ATS-002 S3 AC 10). `others` holds every ID of the other organizations.
async fn run_portal_case(
    app: &AuthApp,
    digest: &TenantDigest,
    own: &Tenant,
    target: &Tenant,
    mut others: BTreeSet<String>,
    n: u32,
) {
    let now = common::start_time();
    let unit = own.units[0].id;
    let candidate = ats_core::testing::insert_candidate(
        &app.pool,
        own.id,
        unit,
        own.users[0].id,
        "Portal Caller",
        &format!("portal-caller-{n}@example.com"),
        now,
    )
    .await;
    // A ledger row of the other organization's candidate, to ask for as a receipt.
    let foreign_consent = match target.candidates.first() {
        Some(foreign) => {
            let id = ats_core::ids::ConsentId::new();
            let mut tx = ats_core::testing::tenant_tx(&app.pool, target.id).await;
            ats_core::repo::privacy_consents::append(
                &mut tx,
                &ats_core::privacy::consents::ConsentRecord {
                    id,
                    business_unit_id: foreign.unit,
                    candidate_id: foreign.id,
                    purpose: ats_core::country_packs::Purpose::AiScoring,
                    action: ats_core::privacy::consents::ConsentAction::Granted,
                    notice: ats_core::privacy::consents::NoticeIdentity {
                        pack: "generic".to_owned(),
                        version: 1,
                        locale: ats_core::country_packs::NoticeLocale::EnUs,
                        sha256: "a".repeat(64),
                    },
                    source: ats_core::privacy::consents::ConsentSource::Portal,
                    evidence_message_id: Some(format!("evidence-{n}@ats.veytor.test")),
                    expires_at: None,
                    occurred_at: now,
                },
            )
            .await
            .expect("a foreign ledger row");
            tx.commit().await.unwrap();
            others.insert(id.to_string());
            Some(id)
        }
        None => None,
    };
    let session = || {
        common::portal::insert_portal_session(
            &app.pool,
            own.id,
            unit,
            candidate,
            "evidence@ats.veytor.test",
            now,
        )
    };
    let (_, token) = session().await;
    let me = common::send(
        &app.router,
        common::portal::portal_request(
            "GET",
            "/v1/portal/me",
            Some(token.cookie_value()),
            None,
            common::PEER,
        ),
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
    let notice = &me.json()["notices"]["ai_scoring"];
    let notice = (
        notice["version"].as_u64().unwrap(),
        notice["sha256"].as_str().unwrap().to_owned(),
    );

    let mut checked = 0;
    for (method, path) in documented_operations() {
        let Some(plans) = portal_plans(method, &path, target, foreign_consent, &notice, n) else {
            continue;
        };
        assert!(!plans.is_empty(), "{method} {path}");
        for plan in plans {
            let (_, token) = session().await;
            let before = digest.read(&app.pool).await;
            let request = common::portal::portal_request(
                plan.method,
                &plan.uri,
                Some(token.cookie_value()),
                plan.body.as_ref(),
                &next_peer(),
            );
            let response = common::send(&app.router, request).await;
            // A link request finishes in the background.
            app.background.idle().await;
            let after = digest.read(&app.pool).await;
            let what = format!(
                "portal {} {}: {} {}",
                plan.method, plan.uri, response.status, response.text
            );
            assert!(response.status.as_u16() < 500, "{what}");
            if plan.foreign {
                assert_eq!(response.status, 404, "{what}");
                assert_eq!(after, before, "a row changed: {what}");
            } else {
                assert_others_unchanged(&before, &after, own, &what);
            }
            let text = without_instance(&response.text);
            for id in &others {
                assert!(
                    !text.contains(id.as_str()),
                    "another organization's ID {id}: {what}"
                );
            }
            checked += 1;
        }
    }
    assert!(checked >= 7, "{checked}");
}

/// Scores the first candidate of `tenant`, if it has one, with the test AI feature under a fresh
/// grant: one row in each of the AI audit tables. Returns the entry's ID.
async fn score_first_candidate(app: &AuthApp, tenant: &Tenant) -> Option<String> {
    let candidate = tenant.candidates.first()?;
    // An hour before the clock: the portal case later appends a ledger row for this candidate
    // at the clock's time.
    let granted_at = ats_core::ai::Clock::now(app.clock.as_ref())
        .checked_sub(jiff::SignedDuration::from_hours(1))
        .unwrap();
    ats_core::testing::ai_feature::append_consent(
        &app.pool,
        tenant.id,
        candidate.unit,
        candidate.id,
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
    match feature
        .score(
            tenant.id,
            candidate.unit,
            candidate.id,
            ats_core::privacy::audit::Actor::System,
        )
        .await
        .expect("score")
    {
        ats_core::testing::ai_feature::ScoreOutcome::Stored(id) => Some(id.to_string()),
        other => panic!("{other:?}"),
    }
}

/// Stores an LLM configuration for `tenant` with an encrypted key, under the test key of every
/// [`AuthApp`] router. Its model name and base URL carry the organization's ID.
async fn store_llm_credentials(pool: &sqlx::PgPool, tenant: &Tenant) {
    let valid = ats_core::llm_credentials::validate(ats_core::llm_credentials::CredentialsInput {
        provider: "gemini".to_owned(),
        base_url: Some(format!("https://llm.example.com/{}", tenant.id)),
        model: format!("model-{}", tenant.id),
        embedding_model: None,
        api_key: Some(ats_core::secret::Secret::new(format!("sk-{}", tenant.id))),
    })
    .expect("a valid configuration");
    let mut tx = ats_core::testing::tenant_tx(pool, tenant.id).await;
    ats_core::llm_credentials::save(
        &mut tx,
        Some(&common::test_secret_keys()),
        valid,
        tenant.users[0].id,
        common::start_time(),
    )
    .await
    .expect("store LLM credentials");
    tx.commit().await.expect("commit");
}

/// The number of generated cases of the property, in each test binary and edition.
pub const CASES: u32 = 64;

/// The fixed, distinct seeds of the shards the [`CASES`] run in, one test per shard, so that the
/// test runner runs the shards in parallel. Each shard runs `CASES / SHARD_SEEDS.len()` cases.
///
/// Four consecutive seeds whose cases call every operation as every organization role and as
/// members with each business unit role alone (in an active unit they read, against an
/// organization with candidates), with none, and with several
/// ([`the_shards_call_as_every_role`]).
pub const SHARD_SEEDS: [u64; 4] = [
    0x5eed_7a1e_0000_004c,
    0x5eed_7a1e_0000_004d,
    0x5eed_7a1e_0000_004e,
    0x5eed_7a1e_0000_004f,
];

const CASES_PER_SHARD: u32 = CASES / SHARD_SEEDS.len() as u32;

// The shards run every case, none twice: the same total, from distinct seeds.
const _: () = {
    assert!(CASES == 64);
    assert!(CASES_PER_SHARD * SHARD_SEEDS.len() as u32 == CASES);
    let mut i = 0;
    while i < SHARD_SEEDS.len() {
        let mut j = i + 1;
        while j < SHARD_SEEDS.len() {
            assert!(SHARD_SEEDS[i] != SHARD_SEEDS[j]);
            j += 1;
        }
        i += 1;
    }
};

/// The test runner's configuration for `cases` cases generated from `seed`.
fn config(seed: u64, cases: u32) -> Config {
    Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        ..Config::default()
    }
}

/// Runs shard `shard` (from 0) of the property: its share of the [`CASES`], generated from its
/// seed.
pub fn check_shard(shard: usize) {
    check(SHARD_SEEDS[shard], CASES_PER_SHARD);
}

/// The number of cases the fresh-seed shard runs, on top of the [`CASES`] of the fixed shards:
/// it adds cases, it never replaces fixed ones, and it keeps its own runtime well inside the
/// per-test budget of the fixed shards.
pub const FRESH_CASES: u32 = 8;

/// The seed of the fresh shard: the `VEYTOR_ISOLATION_SEED` environment variable (decimal, or
/// hexadecimal with a `0x` prefix) when set, so a failure that prints its seed reproduces by
/// rerunning with that value; otherwise a fresh seed from the system clock and this process.
/// A set but unparsable value is a failure, not a silent fresh seed.
pub fn fresh_seed() -> u64 {
    if let Ok(value) =
        std::env::var("VEYTOR_ISOLATION_SEED").or_else(|_| std::env::var("TALVORO_ISOLATION_SEED"))
    {
        let value = value.trim();
        let parsed = if let Some(hex) = value.strip_prefix("0x") {
            u64::from_str_radix(hex, 16)
        } else {
            value.parse()
        };
        return parsed
            .unwrap_or_else(|_| panic!("VEYTOR_ISOLATION_SEED is not a u64 seed: {value:?}"));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or_default();
    nanos ^ (std::process::id() as u64).rotate_left(32) ^ 0x0005_eedf_12e5_u64
}

/// Runs the fresh-seed shard of the property: [`FRESH_CASES`] cases generated from
/// [`fresh_seed`]. A failure prints the seed; rerunning with `VEYTOR_ISOLATION_SEED` set to
/// that seed reproduces the same generated cases.
pub fn check_fresh_shard() {
    check(fresh_seed(), FRESH_CASES);
}

/// Runs the property: `cases` cases generated from `seed`, as a role that cannot bypass
/// row-level security.
///
/// Each case runs on a database of its own, created and migrated for it: the organizations of
/// one case are all the organizations its digests compare, and the rows of earlier cases never
/// make a later case slower.
fn check(seed: u64, cases: u32) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let email = Arc::new(ats_core::email::RecordingEmailSender::new());
    // The tenant tables, listed once on a migrated database: every case's database has the same
    // migrations. The digest covers the S6 tables: invitations, their memberships, and reset
    // tokens.
    let digest = runtime.block_on(async {
        let app = AuthApp::with_email(email.clone()).await;
        common::assert_rls_applies(&app.pool).await;
        TenantDigest::new(&app.pool).await
    });
    let tables = digest.tables();
    for table in [
        "candidate_sourcing_profiles",
        "job_prospects",
        "outreach_sequences",
        "outreach_link_key_revocations",
        "ai_audit_chain_heads",
        "ai_audit_payloads",
        "ai_scoring_audit_logs",
        "api_keys",
        "assessment_templates",
        "assessment_submissions",
        "audit_logs",
        "candidates",
        "invitations",
        "invitation_memberships",
        "interviews",
        "interview_transcript_segments",
        "interview_pending_uploads",
        "interview_attempts",
        "interview_turns",
        "jobs",
        "job_openings",
        "job_approvals",
        "career_site_revisions",
        "password_reset_tokens",
        "business_unit_memberships",
        "portal_links",
        "portal_sessions",
        "privacy_consents",
        "privacy_requests",
        "sessions",
        "llm_credentials",
        "webhook_deliveries",
        "webhook_endpoints",
        "webhook_events",
        "sso_oidc_configurations",
        "sso_sign_in_flows",
    ] {
        assert!(tables.contains(&table.to_owned()), "{table} in {tables:?}");
    }
    let mut runner = TestRunner::new(config(seed, cases));
    let counter = AtomicU32::new(0);
    let result = runner.run(&case(), |case| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        runtime.block_on(async {
            let mut app = AuthApp::with_email(email.clone()).await;
            app.configure_screening_with(|mut state| {
                state.assessment_link_key = Some(
                    ats_core::assessments::credential::AssessmentLinkKey::parse(
                        ats_core::testing::TEST_OFFER_LINK_KEY,
                    )
                    .unwrap(),
                );
                state
            });
            common::assert_rls_applies(&app.pool).await;
            run_case(&app, &digest, &email, case, n).await;
        });
        Ok(())
    });
    if let Err(err) = result {
        panic!("isolation seed {seed:#018x} ({seed}): {err}");
    }
    // Every case ran, none more (a failing case would have shrunk, and panicked above).
    assert_eq!(
        counter.load(Ordering::SeqCst),
        cases,
        "isolation seed {seed:#018x} ({seed})"
    );
}

#[test]
fn every_documented_operation_has_a_request_builder() {
    let tenant = |slug: &str| Tenant {
        id: ats_core::ids::OrganizationId::new(),
        slug: slug.to_owned(),
        units: vec![world::Unit {
            id: ats_core::ids::BusinessUnitId::new(),
            archived: false,
            external: false,
        }],
        users: vec![world::User {
            id: ats_core::ids::UserId::new(),
            email: format!("{slug}@example.com"),
            role: ats_core::auth::OrgRole::Owner,
            memberships: Default::default(),
        }],
        invitations: vec![world::Invitation {
            id: ats_core::ids::InvitationId::new(),
            token: UNKNOWN_TOKEN.to_owned(),
        }],
        candidates: Vec::new(),
        jobs: Vec::new(),
        open_job: world::Job {
            id: ats_core::ids::JobId::new(),
            unit: ats_core::ids::BusinessUnitId::new(),
            opening: ats_core::ids::JobOpeningId::new(),
        },
        pending_job: world::Job {
            id: ats_core::ids::JobId::new(),
            unit: ats_core::ids::BusinessUnitId::new(),
            opening: ats_core::ids::JobOpeningId::new(),
        },
        pending_approval: ats_core::ids::JobApprovalId::new(),
        pipeline: ats_core::testing::pipeline::PipelineApplicationFixture {
            job_id: uuid::Uuid::new_v4(),
            candidate_id: ats_core::ids::CandidateId::new(),
            applied_stage_id: uuid::Uuid::new_v4(),
            interview_stage_id: uuid::Uuid::new_v4(),
            application_id: uuid::Uuid::new_v4(),
            transition_id: uuid::Uuid::new_v4(),
        },
        api_key: ats_core::ids::ApiKeyId::new(),
        mcp_key: ats_core::ids::ApiKeyId::new(),
        gate_proposal: uuid::Uuid::new_v4(),
        interviewer_pool: uuid::Uuid::new_v4(),
        scheduling_link: uuid::Uuid::new_v4(),
        scheduled_event: uuid::Uuid::new_v4(),
        recorded_interview: uuid::Uuid::new_v4(),
        account: ats_core::ids::ChannelAccountId::new(),
        question_sets: vec![ats_core::ids::ScreeningQuestionSetId::new()],
        screening_session: uuid::Uuid::new_v4(),
        screening_message: uuid::Uuid::new_v4(),
        career_site_slug: format!("site-{slug}"),
        career_site_revision: ats_core::ids::CareerSiteRevisionId::new(),
    };
    let (own, target) = (tenant("own"), tenant("target"));
    let missing: Vec<_> = documented_operations()
        .into_iter()
        .filter(|(method, path)| plans(method, path, &own, &own.users[0], &target, 0).is_none())
        .collect();
    assert!(
        missing.is_empty(),
        "operations without a request builder: {missing:?}"
    );
}

/// The role the caller holds in the unit [`readable_unit`] picks for it, from the case's spec:
/// the first active unit, in the organization's order, with a membership of the caller. `None`
/// for owners and admins (who read every unit) and for members without an active unit.
fn readable_unit_role(
    tenant: &TenantSpec,
    caller: usize,
) -> Option<ats_core::auth::permissions::BusinessUnitRole> {
    let memberships = tenant.memberships(caller);
    (0..tenant.units.len())
        .filter(|&unit| !tenant.units[unit].archived)
        .find_map(|unit| {
            memberships
                .iter()
                .find(|&&(index, _)| index == unit)
                .map(|&(_, role)| role)
        })
}

/// The shards' cases call every operation as an owner, an admin, and members with no unit, with
/// each business unit role alone, and with several roles: generated from the shards' seeds by
/// the same generator and runner configuration as [`check`], without a database.
///
/// A stored role is not enough: for each business unit role there is also a case whose caller
/// holds that role alone, in an active unit it can read, while the target organization has a
/// candidate. Only then are the other organization's candidates requested under a unit the
/// caller reads with that role.
#[test]
fn the_shards_call_as_every_role() {
    use ats_core::auth::OrgRole;
    use ats_core::auth::permissions::BusinessUnitRole;

    let grants = std::cell::RefCell::new(BTreeSet::new());
    let reachable = std::cell::RefCell::new(BTreeSet::new());
    for seed in SHARD_SEEDS {
        let mut runner = TestRunner::new(config(seed, CASES_PER_SHARD));
        runner
            .run(&case(), |case| {
                let (own, caller) = case.caller_indices();
                let tenant = &case.tenants[own];
                let memberships = tenant.memberships(caller);
                let units: BTreeSet<String> = memberships
                    .iter()
                    .map(|(_, role)| format!("{role:?}"))
                    .collect();
                grants
                    .borrow_mut()
                    .insert((format!("{:?}", tenant.users[caller].role), units));
                let target_has_candidates =
                    !case.tenants[case.target_index()].candidates.is_empty();
                if let ([(_, alone)], Some(readable)) =
                    (memberships.as_slice(), readable_unit_role(tenant, caller))
                    && *alone == readable
                    && target_has_candidates
                {
                    reachable.borrow_mut().insert(format!("{readable:?}"));
                }
                Ok(())
            })
            .unwrap();
    }
    let grants = grants.into_inner();
    let reachable = reachable.into_inner();
    let has = |role: OrgRole, units: &[BusinessUnitRole]| {
        let units = units.iter().map(|role| format!("{role:?}")).collect();
        grants.contains(&(format!("{role:?}"), units))
    };
    assert!(has(OrgRole::Owner, &[]), "{grants:?}");
    assert!(has(OrgRole::Admin, &[]), "{grants:?}");
    assert!(has(OrgRole::Member, &[]), "{grants:?}");
    for role in BusinessUnitRole::ALL {
        assert!(has(OrgRole::Member, &[role]), "{role:?} alone: {grants:?}");
        assert!(
            reachable.contains(&format!("{role:?}")),
            "{role:?} alone in a readable unit, with foreign candidates: {reachable:?}"
        );
    }
    assert!(
        grants.iter().any(|(_, units)| units.len() > 1),
        "{grants:?}"
    );
}
