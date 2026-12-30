//! The candidate privacy portal (consent and privacy spec §7.3, §7.4): sign-in by magic link, the
//! signed-in candidate's overview, and consent with receipts.
//!
//! - **No candidate enumeration (decision B1).** A link request answers the same `202` with the
//!   same empty body whatever the organization and the address: the lookup, the links, and the
//!   emails run after the response, so neither the body nor the response time depends on the
//!   account. Only the per-IP limit (`429`), `Origin` (`403`), and a malformed body (`422`)
//!   answer differently, and none of them depends on the account either.
//! - **Separation.** Every route that needs a signed-in candidate takes [`PortalContext`], which
//!   reads only the portal cookie; no route here takes `AuthContext`. A request with an
//!   `Authorization` header is refused on every portal route.
//!
//! Security events are logged with IDs only: never an organization slug, an email, or a token.

use ats_core::privacy::ai_audit::{AiEvaluationSummary, EvaluationCursor};
use ats_core::resumes::hooks::Hooks;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ats_core::auth::link_token::LinkToken;
use ats_core::auth::validate;
use ats_core::country_packs::{NoticeKind, NoticeLocale, Purpose};
use ats_core::db::DbError;
use ats_core::email::EmailError;
use ats_core::ids::{CandidateId, ConsentId, OrganizationId, PortalLinkId};
use ats_core::portal::PortalAccess;
use ats_core::portal::consents::{self, ConsentError, ConsentRequest, Decision, Receipt};
use ats_core::portal::email_intents;
use ats_core::portal::emails::{self, PortalEmail, PortalEmailKind};
use ats_core::portal::links::{self, LinkRequest, RedeemError};
use ats_core::portal::overview::{self, PortalOverview};
use ats_core::portal::throttle::PortalLinkThrottle;
use ats_core::portal::{message_domain, open_path};
use ats_core::privacy::audit::TraceId;
use ats_core::privacy::consents::{ConsentState, ConsentStatus};
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::auth::portal::{
    PortalSession, admit_portal_request, cleared_confirmation_cookies, cleared_portal_cookies,
    confirmation_token, portal_cookie, portal_token,
};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::candidates::CandidateLocale;
use crate::routes::team::invalid_field;

/// A magic link request.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalLinkRequest {
    /// The organization's slug, from the portal's address.
    pub organization_slug: String,
    /// Compared case-insensitively after trimming. A magic link goes to an email address, so a
    /// request without one is answered like an address no candidate holds: `202`, nothing sent.
    /// A candidate without an email signs in with a one-time code to their phone instead.
    #[serde(default)]
    pub email: Option<String>,
}

impl fmt::Debug for PortalLinkRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalLinkRequest([REDACTED])")
    }
}

/// A magic link to redeem.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalSessionRequest {
    /// From the link's fragment.
    pub token: String,
}

impl fmt::Debug for PortalSessionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalSessionRequest([REDACTED])")
    }
}

/// The state of one consent purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsentStatusBody {
    Active,
    Withdrawn,
    Expired,
    None,
}

impl From<ConsentStatus> for ConsentStatusBody {
    fn from(status: ConsentStatus) -> Self {
        match status {
            ConsentStatus::Active => Self::Active,
            ConsentStatus::Withdrawn => Self::Withdrawn,
            ConsentStatus::Expired => Self::Expired,
            ConsentStatus::None => Self::None,
        }
    }
}

/// A consent purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PurposeBody {
    AiScoring,
    InterviewRecording,
    TalentPool,
}

impl From<Purpose> for PurposeBody {
    fn from(purpose: Purpose) -> Self {
        match purpose {
            Purpose::AiScoring => Self::AiScoring,
            Purpose::InterviewRecording => Self::InterviewRecording,
            Purpose::TalentPool => Self::TalentPool,
        }
    }
}

/// The state of one purpose, as staff see it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ConsentStateBody {
    pub status: ConsentStatusBody,
    /// Since when the status holds. `null` for `none`.
    #[schema(format = "date-time")]
    pub since: Option<String>,
    /// When an active grant expires (`talent_pool`). `null` otherwise.
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
}

impl From<&ConsentState> for ConsentStateBody {
    fn from(state: &ConsentState) -> Self {
        Self {
            status: state.status.into(),
            since: state.since.map(|at| at.to_string()),
            expires_at: state.expires_at.map(|at| at.to_string()),
        }
    }
}

/// The state of every purpose, from the consent ledger.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ConsentSummary {
    pub ai_scoring: ConsentStateBody,
    pub interview_recording: ConsentStateBody,
    pub talent_pool: ConsentStateBody,
}

impl ConsentSummary {
    /// The summary of `state(purpose)` for each purpose.
    pub fn from_states(state: impl Fn(Purpose) -> ConsentState) -> Self {
        Self {
            ai_scoring: (&state(Purpose::AiScoring)).into(),
            interview_recording: (&state(Purpose::InterviewRecording)).into(),
            talent_pool: (&state(Purpose::TalentPool)).into(),
        }
    }
}

/// The state of one purpose, as the candidate sees it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalConsentState {
    pub status: ConsentStatusBody,
    #[schema(format = "date-time")]
    pub since: Option<String>,
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
    /// The latest ledger row, whose receipt `getPortalConsentReceipt` returns. `null` for
    /// `none`.
    #[schema(value_type = Option<String>, format = "uuid")]
    pub receipt_id: Option<Uuid>,
}

impl PortalConsentState {
    /// `expires_at` is `null` in a phone session (Board decision of 2026-12-16): the stored
    /// expiry comes from the effective profile, so a unit-only date could differ from the real
    /// lapse day. An email-link session keeps the stored date.
    fn of(state: &ConsentState, phone: bool) -> Self {
        Self {
            status: state.status.into(),
            since: state.since.map(|at| at.to_string()),
            expires_at: (!phone)
                .then(|| state.expires_at.map(|at| at.to_string()))
                .flatten(),
            receipt_id: state.latest.map(ConsentId::as_uuid),
        }
    }
}

/// The state of every purpose, as the candidate sees it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalConsents {
    pub ai_scoring: PortalConsentState,
    pub interview_recording: PortalConsentState,
    pub talent_pool: PortalConsentState,
}

/// A notice in the candidate's locale.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NoticeBody {
    pub version: u32,
    /// SHA-256 of the notice template, 64 lowercase hex digits. A grant names it.
    pub sha256: String,
    /// The notice, filled for this controller (Markdown).
    pub text: String,
}

/// The privacy notice and one notice per purpose.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalNotices {
    pub privacy: NoticeBody,
    pub ai_scoring: NoticeBody,
    pub interview_recording: NoticeBody,
    pub talent_pool: NoticeBody,
}

/// The candidate's own record.
#[derive(Clone, Serialize, ToSchema)]
pub struct PortalCandidateBody {
    pub full_name: String,
    /// `null` for a candidate who holds no email.
    pub email: Option<String>,
    /// `null` for a candidate who holds no phone.
    pub phone: Option<String>,
    pub locale: CandidateLocale,
}

/// The controller: the organization and the business unit that hold the candidate's data.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalController {
    pub organization_name: String,
    pub business_unit_name: String,
    /// ISO 3166-1 alpha-2.
    pub country_code: String,
    /// `null` when the unit has none; the notices then point to the portal.
    pub privacy_contact_email: Option<String>,
}

/// Response deadlines for each right, in calendar days.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ResponseDays {
    pub export: u32,
    pub erasure: u32,
    pub review: u32,
}

/// The effective privacy profile's deadlines and the candidate's dates.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalProfile {
    pub response_days: ResponseDays,
    /// When the candidate's data is due for anonymization. `null` in a phone session.
    #[schema(format = "date-time")]
    pub retention_until: Option<String>,
    /// The end of the legal hold after the last activity. `null` without a legal hold, and in a
    /// phone session.
    #[schema(format = "date-time")]
    pub legal_hold_until: Option<String>,
}

/// An AI evaluation of the candidate's data, from the AI audit log.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(untagged)]
pub enum PortalAiEvaluation {
    Visible(VisiblePortalAiEvaluation),
    RecipientUnverified(super::candidate_exports::RecipientUnverifiedEvaluation),
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VisiblePortalAiEvaluation {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(format = "date-time")]
    pub occurred_at: String,
    pub purpose: PurposeBody,
    pub feature: String,
    pub provider: String,
    pub model: String,
}

/// A privacy request of the candidate.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalPrivacyRequest {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// `export`, `erasure`, `human_review`, or `dispute`.
    pub kind: String,
    /// `awaiting_identity_check`, `open`, `scheduled`, `completed`, or `rejected`.
    pub status: String,
    /// How the request arrived: `portal`, `in_person`, `phone_call`, `letter`, or `other`.
    pub received_via: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// `null` in a phone session, at every tier.
    #[schema(format = "date-time")]
    pub due_at: Option<String>,
    #[schema(format = "date-time")]
    pub completed_at: Option<String>,
    /// Set on a completed export. Null otherwise. Absent in a phone session.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<crate::fast_apply_contract::PrivacyRequestCompleteness>)]
    pub completeness: Option<Option<crate::fast_apply_contract::PrivacyRequestCompleteness>>,
    /// Absent in a phone session, which never learns whether an answer exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_response: Option<bool>,
}

/// What the privacy portal shows the signed-in candidate.
// `Debug` never shows the name or the email (REL-08).
#[derive(Clone, Serialize, ToSchema)]
pub struct PortalMe {
    /// Opaque, non-secret reference to the session that supplied this overview.
    pub session_reference: String,
    /// `email_link`, `phone_code`, or `recovery_code`; the last two are phone sessions.
    pub signed_in_with: String,
    /// Whether the portal should offer the consent grant now.
    pub can_grant_consent: bool,
    /// Why not: `not_enrolled`, `sign_in_again`, or `shared_number`. `null` when it can.
    pub grant_blocked_reason: Option<String>,
    /// `null` on an unenrolled phone.
    pub candidate: Option<PortalCandidateBody>,
    pub controller: PortalController,
    pub profile: PortalProfile,
    pub notices: PortalNotices,
    pub consents: PortalConsents,
    /// The AI evaluations of the candidate's data, newest first. `null` in a phone session.
    pub ai_evaluations: Option<Vec<PortalAiEvaluation>>,
    /// Passed to `GET /v1/portal/ai-evaluations` to read the evaluations older than the latest
    /// 50 above. `null` when there are none, and in a phone session.
    pub ai_evaluations_next_cursor: Option<String>,
    /// Privacy requests of the signed-in candidate.
    pub requests: Vec<PortalPrivacyRequest>,
}

impl fmt::Debug for PortalMe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortalMe")
            .field("controller", &self.controller)
            .field("consents", &self.consents)
            .finish_non_exhaustive()
    }
}

pub(crate) fn portal_me(overview: PortalOverview, session_reference: String) -> PortalMe {
    let notice = |kind: NoticeKind| {
        let notice = &overview.notices[&kind];
        NoticeBody {
            version: notice.version,
            sha256: notice.sha256.clone(),
            text: notice.text.clone(),
        }
    };
    let phone = overview.signed_in_with != "email_link";
    let consent = |purpose: Purpose| PortalConsentState::of(&overview.consents[&purpose], phone);
    PortalMe {
        session_reference,
        signed_in_with: overview.signed_in_with.to_owned(),
        can_grant_consent: overview.can_grant_consent,
        grant_blocked_reason: overview.grant_blocked_reason.map(str::to_owned),
        candidate: overview
            .candidate
            .as_ref()
            .map(|candidate| PortalCandidateBody {
                full_name: candidate.full_name.clone(),
                email: candidate.email.clone(),
                phone: candidate.phone.clone(),
                locale: candidate.locale.into(),
            }),
        controller: PortalController {
            organization_name: overview.controller.organization_name.clone(),
            business_unit_name: overview.controller.business_unit_name.clone(),
            country_code: overview.controller.country_code.clone(),
            privacy_contact_email: overview.controller.privacy_contact_email.clone(),
        },
        profile: PortalProfile {
            response_days: ResponseDays {
                export: overview.profile.response_days.export,
                erasure: overview.profile.response_days.erasure,
                review: overview.profile.response_days.review,
            },
            retention_until: overview.profile.retention_until.map(|at| at.to_string()),
            legal_hold_until: overview.profile.legal_hold_until.map(|at| at.to_string()),
        },
        notices: PortalNotices {
            privacy: notice(NoticeKind::Privacy),
            ai_scoring: notice(NoticeKind::Purpose(Purpose::AiScoring)),
            interview_recording: notice(NoticeKind::Purpose(Purpose::InterviewRecording)),
            talent_pool: notice(NoticeKind::Purpose(Purpose::TalentPool)),
        },
        consents: PortalConsents {
            ai_scoring: consent(Purpose::AiScoring),
            interview_recording: consent(Purpose::InterviewRecording),
            talent_pool: consent(Purpose::TalentPool),
        },
        ai_evaluations: overview
            .ai_evaluations
            .as_ref()
            .map(|evaluations| evaluations.iter().filter_map(evaluation_body).collect()),
        ai_evaluations_next_cursor: overview.ai_evaluations_next.map(EvaluationCursor::encode),
        requests: overview
            .requests
            .into_iter()
            .map(|request| PortalPrivacyRequest {
                id: request.id,
                kind: request.kind.as_str().to_owned(),
                status: request.status.as_str().to_owned(),
                received_via: request
                    .received_via
                    .map_or("portal", |via| via.as_str())
                    .to_owned(),
                created_at: request.created_at.to_string(),
                due_at: request.due_at.map(|at| at.to_string()),
                completed_at: request.completed_at.map(|at| at.to_string()),
                completeness: request
                    .has_response
                    .map(|_| request.completeness.map(Into::into)),
                has_response: request.has_response,
            })
            .collect(),
    }
}

/// The public origin notices and links are built from. Without one, no link can be sent.
pub(crate) fn public_origin(state: &AppState) -> &str {
    state.auth.public_origin.as_deref().unwrap_or_default()
}

/// The request ID, when it is one Veytor generated: the only form `audit_logs` keeps.
fn audit_trace_id(request_id: &Option<Extension<RequestId>>) -> Option<TraceId> {
    TraceId::parse(trace_id(request_id))
}

/// Refuses a request with an `Authorization` header: a portal request never carries a Bearer key
/// (ADR 0004 §6). An extractor from the request parts, so it answers before the body is read and
/// a Bearer key gets `401` whatever the body.
pub struct NoAuthorization;

impl<S: Send + Sync> FromRequestParts<S> for NoAuthorization {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if parts.headers.contains_key(AUTHORIZATION) {
            return Err(ApiError::Unauthenticated);
        }
        Ok(Self)
    }
}

/// A permit of the link work, or `None` when none is free within `wait`.
async fn admit_link_work(gate: &Arc<Semaphore>, wait: Duration) -> Option<OwnedSemaphorePermit> {
    tokio::time::timeout(wait, gate.clone().acquire_owned())
        .await
        .ok()?
        .ok()
}

/// Request a privacy portal link.
///
/// For each candidate with this email in the organization who is not anonymized, in every
/// business unit, a single-use link to `/privacy/{organization_slug}/open` that works for 24
/// hours is emailed in the candidate's locale. At most 3 emails per organization and email per
/// hour. The response is the same `202` with the same empty body in every case: an unknown
/// organization or email, an anonymized candidate, several candidates, and an address over its
/// limit. The request must carry `Origin` equal to the public origin.
#[utoipa::path(
    post,
    path = "/v1/portal/links",
    tag = "portal",
    operation_id = "requestPortalLink",
    request_body = PortalLinkRequest,
    responses(
        (status = 202, description = "Accepted. The same empty response whether or not a candidate exists."),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, which no portal request may.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Code: `email.invalid`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (
            status = 429,
            description = "Rate Limited: too many link requests from this address (20 per hour).",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets.")),
        ),
        (status = 503, description = "Service Unavailable: too many portal requests are in progress. Nothing was done; retry the request later. The answer does not depend on the account.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn request_portal_link(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(client_ip): ClientIp,
    _: NoAuthorization,
    ApiJson(request): ApiJson<PortalLinkRequest>,
) -> Result<StatusCode, ApiError> {
    let trace = trace_id(&request_id).to_owned();
    let email = request
        .email
        .as_deref()
        .map(|email| {
            validate::email(email).map_err(|reason| {
                ApiError::Validation(vec![invalid_field(
                    "/email",
                    "email",
                    reason,
                    "The email address",
                )])
            })
        })
        .transpose()?;
    // Admission comes before the first pool connection, so a
    // burst of link requests cannot take the connections unrelated requests need. The answer to
    // "no capacity" does not depend on the account, so the uniform `202` is not weakened.
    let admission = admit_portal_request(&state).await?;
    let now = state.clock.now();
    if let Err(retry_after) = PortalLinkThrottle::new(state.pool.clone())
        .take_ip(client_ip, now)
        .await?
    {
        tracing::info!(
            event = "portal.link.rate_limited",
            outcome = "rate_limited",
            limit = "ip",
            retry_after_secs = retry_after.as_secs(),
            trace_id = trace,
            "security event"
        );
        return Err(ApiError::RateLimited { retry_after });
    }
    // The public gate ends with the public part of the request: how long the work below takes
    // depends on the account.
    drop(admission);
    let Some(email) = email else {
        tracing::info!(
            event = "portal.link.requested",
            outcome = "no_email",
            trace_id = trace,
            "security event"
        );
        return Ok(StatusCode::ACCEPTED);
    };
    let (Some(sender), Some(origin)) = (state.email.clone(), state.auth.public_origin.clone())
    else {
        tracing::warn!(
            event = "portal.link.requested",
            outcome = "email_not_configured",
            trace_id = trace,
            "security event"
        );
        return Ok(StatusCode::ACCEPTED);
    };
    let pool = state.pool.clone();
    let keys = state.digest_keys.clone();
    let slug = request.organization_slug;
    let audit_trace = audit_trace_id(&request_id);
    let gate = state.link_work_admission.clone();
    let wait = state.link_work_wait;
    // Everything that depends on the account happens after the response (decision B1).
    let tasks = state.background.clone();
    let shutdown = state.live.shutdown_handle();
    state.background.spawn(async move {
        let Some(admission) = admit_link_work(&gate, wait).await else {
            tracing::warn!(
                event = "portal.link.requested",
                outcome = "overloaded",
                trace_id = trace,
                "security event"
            );
            return;
        };
        let domain = message_domain(&origin);
        let stored = links::request(&pool, &keys, &slug, &email, now, &domain).await;
        // Email delivery runs outside the candidate-lock transaction and holds no capacity.
        drop(admission);
        let prepared = match stored {
            Ok(LinkRequest::OverLimit) => {
                tracing::info!(
                    event = "portal.link.requested",
                    outcome = "over_limit",
                    trace_id = trace,
                    "security event"
                );
                return;
            }
            Ok(LinkRequest::Prepared(prepared)) => prepared,
            Err(err) => {
                tracing::error!(
                    event = "portal.link.requested",
                    outcome = "database_error",
                    error = %err,
                    trace_id = trace,
                    "security event"
                );
                return;
            }
        };
        if prepared.is_empty() {
            tracing::info!(
                event = "portal.link.requested",
                outcome = "not_sent",
                trace_id = trace,
                "security event"
            );
        }
        for link in prepared {
            let recipient = &link.recipient;
            let url = link
                .token
                .link(&origin, &open_path(&recipient.organization_slug));
            let built = emails::build(&PortalEmail {
                kind: PortalEmailKind::Link,
                link_id: link.link_id,
                to: &recipient.email,
                locale: recipient.locale,
                organization_name: &recipient.organization_name,
                business_unit_name: &recipient.business_unit_name,
                link: &url,
                expires_at: link.expires_at,
                notice: None,
                message_id: &link.message_id,
            });
            let sent = match built {
                Ok(email) => sender.send(email).await.map(|_| ()),
                Err(err) => Err(err),
            };
            if let Err(err) = &sent {
                tracing::warn!(
                    event = "portal.link.requested",
                    outcome = err.kind(),
                    organization_id = %recipient.organization_id,
                    candidate_id = %recipient.candidate_id,
                    trace_id = trace,
                    "security event"
                );
                // The provider's reply was lost, so the email may have left: the intent stays,
                // and the sweep records the outcome as unknown.
                if matches!(err, EmailError::Unavailable) {
                    continue;
                }
            }
            let record = LinkRecord {
                pool: pool.clone(),
                gate: gate.clone(),
                organization: recipient.organization_id,
                candidate: recipient.candidate_id,
                link: link.link_id,
                sent: sent.is_ok(),
                now,
                trace: trace.clone(),
                audit_trace: audit_trace.clone(),
                shutdown: shutdown.clone(),
            };
            // Its own task, so a slow database does not hold back the next candidate's email.
            tasks.spawn(record.write());
        }
    });
    Ok(StatusCode::ACCEPTED)
}

/// How often a record the database refused is tried again, after 1, 2, 4, … seconds.
const LINK_RECORD_RETRIES: u32 = 6;

/// What the provider answered for one link's email, still to be written down.
struct LinkRecord {
    pool: PgPool,
    gate: Arc<Semaphore>,
    organization: OrganizationId,
    candidate: CandidateId,
    link: PortalLinkId,
    sent: bool,
    now: Timestamp,
    trace: String,
    audit_trace: Option<TraceId>,
    /// Turns `true` once the server is asked to stop.
    shutdown: watch::Receiver<bool>,
}

impl LinkRecord {
    /// Waits for capacity however long it takes: the answer is known only here, and the row is
    /// part of the spec (one per candidate actually emailed). If this process ends first, the
    /// sweep records the outcome as unknown.
    ///
    /// A server that is stopping does not wait to try again: after the request to stop, one
    /// more attempt is made, and the intent is left to the sweep.
    async fn write(mut self) {
        for attempt in 0..=LINK_RECORD_RETRIES {
            // The gate is never closed.
            let Ok(_admission) = self.gate.acquire().await else {
                return;
            };
            let last = attempt == LINK_RECORD_RETRIES || *self.shutdown.borrow();
            let written = if self.sent {
                email_intents::record_link_sent(
                    &self.pool,
                    self.organization,
                    self.link,
                    self.now,
                    self.audit_trace.clone(),
                )
                .await
            } else {
                email_intents::drop_link_send(&self.pool, self.organization, self.link, self.now)
                    .await
            };
            drop(_admission);
            if written.is_ok() {
                if self.sent {
                    self.log("sent");
                }
                return;
            }
            if last {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(1 << attempt)) => {}
                true = async { self.shutdown.wait_for(|stop| *stop).await.is_ok() } => {}
            }
        }
        if self.sent {
            self.log("sent_not_recorded");
        }
    }

    fn log(&self, outcome: &'static str) {
        tracing::info!(
            event = "portal.link.requested",
            outcome,
            organization_id = %self.organization,
            candidate_id = %self.candidate,
            trace_id = self.trace,
            "security event"
        );
    }
}

/// Open a privacy portal session with a link.
///
/// The link works once. On success the response sets the `__Host-veytor_portal` cookie
/// (`HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`, no `Domain`). The session belongs to the
/// link's candidate, lasts at most 2 hours, and ends after 30 minutes without activity. The
/// request must carry `Origin` equal to the public origin.
#[utoipa::path(
    post,
    path = "/v1/portal/sessions",
    tag = "portal",
    operation_id = "createPortalSession",
    request_body = PortalSessionRequest,
    responses(
        (
            status = 200,
            description = "Signed in to the portal.",
            body = PortalMe,
            headers(("Set-Cookie" = String, description = "The `__Host-veytor_portal` session cookie. Also clears `__Host-talvoro_portal` of 1.0.0.")),
        ),
        (status = 400, description = "Invalid Token: the link is unknown, expired, or used.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, which no portal request may.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin. The link still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized: the candidate's personal data was erased.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "No cookie is set. For urn:talvoro:problem:service-unavailable, the database confirmed a rollback: retry with the same link. For urn:talvoro:problem:portal-link-consumed, the link is spent or may be (the commit outcome is unknown, or sign-in could not finish after it): request a new link.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_portal_session(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    _: NoAuthorization,
    ApiJson(request): ApiJson<PortalSessionRequest>,
) -> Result<Response, ApiError> {
    let trace = trace_id(&request_id).to_owned();
    let token = LinkToken::parse(&request.token).ok_or(ApiError::InvalidToken)?;
    let _admission = admit_portal_request(&state).await?;
    let redeemed = links::redeem(
        &state.pool,
        &state.digest_keys,
        &token,
        state.clock.as_ref(),
        audit_trace_id(&request_id),
    )
    .await
    .map_err(redeem_error)?;
    let principal = &redeemed.principal;
    tracing::info!(
        event = "portal.signed_in",
        outcome = "success",
        organization_id = %principal.organization_id(),
        candidate_id = %principal.candidate_id,
        portal_session_id = %principal.session_id,
        trace_id = trace,
        "security event"
    );
    // The request carries no portal cookie yet. Revalidate the new session under the lock
    // before loading the overview so a correction cannot change the email between these steps.
    let mut tx = principal
        .begin(&state.pool, PortalAccess::Read, state.clock.as_ref())
        .await
        .map_err(after_link_consumed)?
        .ok_or(ApiError::InvalidToken)?;
    let me = overview::overview(
        &mut tx,
        principal,
        state.clock.now(),
        public_origin(&state),
        None,
    )
    .await
    .map_err(after_link_consumed)?
    .ok_or(ApiError::InvalidToken)?;
    tx.commit().await.map_err(after_link_consumed)?;
    let mut response = (
        StatusCode::OK,
        Json(portal_me(me, principal.session_id.to_string())),
    )
        .into_response();
    let response_headers = response.headers_mut();
    for cookie in portal_cookie(&redeemed.token) {
        response_headers.append(SET_COOKIE, cookie);
    }
    response_headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// The answer to a failed redemption. A failed commit may have spent the link, so the client
/// requests a new one; only a failure before the commit leaves the link usable.
fn redeem_error(err: RedeemError) -> ApiError {
    match err {
        RedeemError::InvalidToken => ApiError::InvalidToken,
        RedeemError::CandidateAnonymized { .. } => ApiError::CandidateAnonymized,
        RedeemError::CommitFailed(err) => ApiError::PortalLinkConsumed(err),
        RedeemError::Database(err) => err.into(),
    }
}

fn after_link_consumed(err: DbError) -> ApiError {
    match err {
        DbError::Unavailable(_) | DbError::LockTimeout | DbError::BudgetExceeded => {
            ApiError::PortalLinkConsumed(err)
        }
        err => err.into(),
    }
}

/// Sign out of the privacy portal and of the application confirmation page.
///
/// Ends every applicant session the request's cookies name, the portal's and the confirmation's,
/// and clears both cookies. Without a valid session it still returns `204`; a staff session is
/// never touched. The request must carry `Origin` equal to the public origin.
#[utoipa::path(
    delete,
    path = "/v1/portal/sessions/current",
    tag = "portal",
    operation_id = "deleteCurrentPortalSession",
    responses(
        (
            status = 204,
            description = "Signed out, or there was no applicant session. Both cookies are cleared.",
            headers(("Set-Cookie" = String, description = "Clears the `__Host-veytor_portal` and `__Host-veytor_confirmation` cookies, and their 1.0.0 names.")),
        ),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin. The sessions are kept.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: too many portal requests are in progress. The sessions and cookies are kept; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_current_portal_session(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // A portal request is never authenticated by a key, and a key never signs an applicant out.
    let keyed = headers.contains_key(AUTHORIZATION);
    let portal = portal_token(&headers).filter(|_| !keyed);
    let confirmation = confirmation_token(&headers).filter(|_| !keyed);
    let _admission = admit_portal_request(&state).await?;
    let ended = ats_core::fast_apply::session::sign_out(
        &state.pool,
        portal.as_ref(),
        confirmation.as_ref(),
        state.clock.now(),
    )
    .await?;
    if let Some((session_id, candidate_id)) = ended.portal {
        tracing::info!(
            event = "portal.signed_out",
            outcome = "success",
            candidate_id = %candidate_id,
            portal_session_id = %session_id,
            trace_id = trace_id(&request_id),
            "security event"
        );
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    let response_headers = response.headers_mut();
    for cookie in cleared_portal_cookies()
        .into_iter()
        .chain(cleared_confirmation_cookies())
    {
        response_headers.append(SET_COOKIE, cookie);
    }
    Ok(response)
}

/// Query of `GET /v1/portal/me`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PortalMeQuery {
    /// `en-US` or `pt-BR`. Only a phone session uses it: it renders the notices in that locale
    /// (`en-US` when absent). A link session ignores it. Any other value is `422`.
    #[serde(default)]
    pub locale: Option<String>,
}

/// The signed-in candidate's privacy overview.
///
/// Their record, the controller, the effective privacy profile's deadlines and dates, every
/// notice in their locale, and the state of each consent.
#[utoipa::path(
    get,
    path = "/v1/portal/me",
    tag = "portal",
    operation_id = "getPortalMe",
    params(PortalMeQuery),
    responses(
        (status = 200, description = "The signed-in candidate's overview.", body = PortalMe),
        (status = 401, description = "Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `locale` is not `en-US` or `pt-BR`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_portal_me(
    State(state): State<AppState>,
    session: PortalSession,
    Query(query): Query<PortalMeQuery>,
) -> Result<Json<PortalMe>, ApiError> {
    let locale = match query.locale.as_deref() {
        None => None,
        Some(tag) => Some(NoticeLocale::parse(tag).ok_or_else(|| {
            ApiError::Validation(vec![FieldError::with_code(
                "/locale",
                "locale.invalid",
                "The locale is not one of en-US and pt-BR.",
            )])
        })?),
    };
    let ctx = session.admit(&state).await?;
    let mut tx = ctx.tenant_tx(PortalAccess::Read).await?;
    let me = overview::overview(
        &mut tx,
        &ctx.principal,
        state.clock.now(),
        public_origin(&state),
        locale,
    )
    .await?
    .ok_or(ApiError::Unauthenticated)?;
    tx.commit().await?;
    Ok(Json(portal_me(me, ctx.principal.session_id.to_string())))
}

fn evaluation_body(evaluation: &AiEvaluationSummary) -> Option<PortalAiEvaluation> {
    if evaluation.recipient_unverified {
        return Some(PortalAiEvaluation::RecipientUnverified(
            super::candidate_exports::RecipientUnverifiedEvaluation {
                id: evaluation.id.to_string(),
                feature: evaluation.feature.clone(),
                occurred_at: evaluation.occurred_at.to_string(),
                recipient_unverified: true,
            },
        ));
    }
    Some(PortalAiEvaluation::Visible(VisiblePortalAiEvaluation {
        id: evaluation.id.as_uuid(),
        occurred_at: evaluation.occurred_at.to_string(),
        purpose: evaluation.purpose?.into(),
        feature: evaluation.feature.clone(),
        provider: evaluation.provider.clone(),
        model: evaluation.model.clone(),
    }))
}

/// The most entries one page of AI evaluations holds.
const MAX_EVALUATIONS: u32 = 100;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PortalEvaluationsQuery {
    /// `next_cursor` of the page before, or `ai_evaluations_next_cursor` of the overview.
    pub cursor: Option<String>,
    /// 1 to 100; 50 without it.
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalAiEvaluationList {
    /// Newest first.
    pub items: Vec<PortalAiEvaluation>,
    /// `null` on the last page.
    pub next_cursor: Option<String>,
}

/// List the signed-in candidate's AI evaluations, newest first.
///
/// Needs a portal session opened by an email link: a phone session reads no evaluation.
#[utoipa::path(
    get,
    path = "/v1/portal/ai-evaluations",
    tag = "portal",
    operation_id = "listPortalAiEvaluations",
    params(PortalEvaluationsQuery),
    responses(
        (status = 200, description = "One page of the candidate's AI evaluations.", body = PortalAiEvaluationList),
        (status = 400, description = "Malformed Request: the cursor or the limit is not valid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "A valid portal session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Identity Check Required: the session was opened by a phone code.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_portal_ai_evaluations(
    State(state): State<AppState>,
    session: PortalSession,
    Query(query): Query<PortalEvaluationsQuery>,
) -> Result<Json<PortalAiEvaluationList>, ApiError> {
    let ctx = session.admit(&state).await?;
    ctx.require_link_session()?;
    let limit = query.limit.unwrap_or(overview::LATEST_EVALUATIONS);
    if !(1..=MAX_EVALUATIONS).contains(&limit) {
        return Err(ApiError::MalformedRequest);
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| EvaluationCursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let mut tx = ctx.tenant_tx(PortalAccess::Read).await?;
    let now = state.clock.now();
    let page = overview::evaluations(&mut tx, &ctx.principal, now, after, limit).await?;
    tx.commit().await?;
    Ok(Json(PortalAiEvaluationList {
        items: page.items.iter().filter_map(evaluation_body).collect(),
        next_cursor: page.next.map(EvaluationCursor::encode),
    }))
}

/// Grant or withdraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsentDecisionAction {
    Grant,
    Withdraw,
}

/// A consent decision, with the notice the candidate saw.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConsentDecision {
    /// Reference from the displayed overview; required after session authentication.
    #[serde(
        default,
        deserialize_with = "crate::auth::portal::deserialize_session_reference"
    )]
    #[schema(value_type = String, required = true, min_length = 1)]
    pub session_reference: Option<String>,
    pub action: ConsentDecisionAction,
    /// The `version` of the purpose's notice the candidate read.
    pub notice_version: u32,
    /// The `sha256` of the purpose's notice the candidate read.
    pub notice_sha256: String,
}

/// The notice a receipt proves.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReceiptNoticeBody {
    /// `us`, `eu`, `br`, or `generic`.
    pub pack: String,
    pub version: u32,
    pub locale: CandidateLocale,
    pub sha256: String,
    /// The notice as shown, filled for this controller. `null` when this build no longer has
    /// that version.
    pub text: Option<String>,
}

/// What the candidate did, as the ledger recorded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsentActionBody {
    Granted,
    Withdrawn,
    Expired,
}

/// A consent receipt: everything the candidate needs to prove what they agreed to.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ConsentReceipt {
    #[schema(value_type = String, format = "uuid")]
    pub consent_id: Uuid,
    pub purpose: PurposeBody,
    pub action: ConsentActionBody,
    #[schema(format = "date-time")]
    pub occurred_at: String,
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
    pub organization_name: String,
    pub business_unit_name: String,
    pub notice: ReceiptNoticeBody,
}

/// The receipt as the candidate sees it. `expires_at` is `null` in a phone session, like the
/// consent state's (Board decision of 2026-12-16).
fn receipt_body(receipt: Receipt, phone: bool) -> ConsentReceipt {
    use ats_core::privacy::consents::ConsentAction;
    let record = receipt.record;
    ConsentReceipt {
        consent_id: record.id.as_uuid(),
        purpose: record.purpose.into(),
        action: match record.action {
            ConsentAction::Granted => ConsentActionBody::Granted,
            ConsentAction::Withdrawn => ConsentActionBody::Withdrawn,
            ConsentAction::Expired => ConsentActionBody::Expired,
        },
        occurred_at: record.occurred_at.to_string(),
        expires_at: (!phone)
            .then(|| record.expires_at.map(|at| at.to_string()))
            .flatten(),
        organization_name: receipt.organization_name,
        business_unit_name: receipt.business_unit_name,
        notice: ReceiptNoticeBody {
            pack: receipt.notice.pack,
            version: receipt.notice.version,
            locale: receipt.notice.locale.into(),
            sha256: receipt.notice.sha256,
            text: receipt.notice.text,
        },
    }
}

/// A purpose's state after a decision, with the receipt of its latest ledger row.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ConsentDecisionResult {
    pub purpose: PurposeBody,
    pub status: ConsentStatusBody,
    #[schema(format = "date-time")]
    pub since: Option<String>,
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
    /// `null` when the candidate never decided (a withdrawal of a purpose never granted).
    pub receipt: Option<ConsentReceipt>,
}

/// A path purpose that is not one of the three names nothing: `404`.
fn purpose(raw: &str) -> Result<Purpose, ApiError> {
    Purpose::parse(raw).ok_or(ApiError::NotFound)
}

/// Grant or withdraw consent.
///
/// `grant` records the purpose's notice the candidate saw, which must be the current one
/// (`409 notice-changed` otherwise); a `talent_pool` grant expires after the pack's talent pool
/// validity. Granting a purpose that is already active under the same notice changes nothing and
/// returns the existing receipt. `withdraw` takes effect at once; withdrawing a purpose that is
/// not active changes nothing. While the candidate's erasure is scheduled behind a legal hold, a
/// grant is refused (`409 erasure-scheduled`) and a withdrawal still works. Only the candidate
/// can do this: no staff route writes consent. The request must carry `Origin` equal to the
/// public origin.
#[utoipa::path(
    put,
    path = "/v1/portal/consents/{purpose}",
    tag = "portal",
    operation_id = "putPortalConsent",
    params(("purpose" = PurposeBody, Path, description = "The consent purpose.")),
    request_body = ConsentDecision,
    responses(
        (status = 200, description = "The purpose's state and the receipt of its latest ledger row.", body = ConsentDecisionResult),
        (status = 401, description = "Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin. `consent.phone_not_enrolled`: a grant on the proof of a phone that is not enrolled for grants, has lapsed, or whose code was requested before the enrollment. `consent.phone_shared_number`: a grant on a number that another record of the organization holds.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such purpose.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Portal Session Changed: the reference belongs to a different session. Notice Changed: the grant names a notice version or hash that is not the current one. Erasure Scheduled: a grant while the candidate's erasure is scheduled behind a legal hold.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized: the candidate's personal data was erased.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the decision may be saved. Do not repeat the request blindly; read the current consent state (`GET /v1/portal/me`) and decide again.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_portal_consent(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    session: PortalSession,
    Path(raw_purpose): Path<String>,
    ApiJson(request): ApiJson<ConsentDecision>,
) -> Result<Json<ConsentDecisionResult>, ApiError> {
    let ctx = session.admit(&state).await?;
    // Built on first use from the pool, so before the transaction holds a connection.
    let resumes = state.resume_queue().await?;
    let mut tx = ctx.tenant_tx(PortalAccess::Write).await?;
    ctx.check_session_reference(request.session_reference.as_deref())?;
    let purpose = purpose(&raw_purpose)?;
    let request = ConsentRequest {
        decision: match request.action {
            ConsentDecisionAction::Grant => Decision::Grant,
            ConsentDecisionAction::Withdraw => Decision::Withdraw,
        },
        notice_version: request.notice_version,
        notice_sha256: request.notice_sha256,
    };
    let outcome = consents::decide(
        &mut tx,
        &ctx.principal,
        purpose,
        &request,
        state.clock.now(),
        audit_trace_id(&request_id),
    )
    .await
    .map_err(|err| match err {
        ConsentError::NotFound => ApiError::Unauthenticated,
        ConsentError::CandidateAnonymized => ApiError::CandidateAnonymized,
        ConsentError::NoticeChanged => ApiError::NoticeChanged,
        ConsentError::ErasureScheduled => ApiError::ErasureScheduled,
        ConsentError::PhoneNotEnrolled => ApiError::PhoneNotEnrolled,
        ConsentError::PhoneSharedNumber => ApiError::PhoneSharedNumber,
        ConsentError::Database(err) => err.into(),
    })?;
    if outcome.written && purpose == Purpose::AiScoring {
        let hooks = Hooks {
            keys: &state.digest_keys,
            queue: resumes,
        };
        let unit = ctx.principal.business_unit_id;
        let candidate = ctx.principal.candidate_id;
        match request.decision {
            Decision::Grant => hooks.consent_granted(&mut tx, unit, candidate).await?,
            Decision::Withdraw => hooks.consent_withdrawn(&mut tx, unit, candidate).await?,
        }
    }
    let receipt = match outcome.record.clone() {
        Some(record) => {
            consents::receipt_for(&mut tx, &ctx.principal, record, public_origin(&state)).await?
        }
        None => None,
    };
    // A lost acknowledgment leaves the decision saved or not: a repeated grant could undo a
    // later withdrawal, so this must not invite a retry.
    tx.commit().await.map_err(ApiError::commit_failed)?;
    if outcome.written {
        tracing::info!(
            event = "portal.consent.changed",
            purpose = purpose.as_str(),
            status = outcome.state.status.as_str(),
            organization_id = %ctx.principal.organization_id(),
            candidate_id = %ctx.principal.candidate_id,
            trace_id = trace_id(&request_id),
            "consent recorded"
        );
    }
    Ok(Json(ConsentDecisionResult {
        purpose: purpose.into(),
        status: outcome.state.status.into(),
        since: outcome.state.since.map(|at| at.to_string()),
        expires_at: (!ctx.principal.proof.is_phone())
            .then(|| outcome.state.expires_at.map(|at| at.to_string()))
            .flatten(),
        receipt: receipt.map(|receipt| receipt_body(receipt, ctx.principal.proof.is_phone())),
    }))
}

/// A consent receipt.
///
/// One ledger row of the signed-in candidate, with the notice it records.
#[utoipa::path(
    get,
    path = "/v1/portal/consents/receipts/{consent_id}",
    tag = "portal",
    operation_id = "getPortalConsentReceipt",
    params(("consent_id" = String, Path, format = "uuid", description = "The ledger row's ID.")),
    responses(
        (status = 200, description = "The receipt.", body = ConsentReceipt),
        (status = 401, description = "Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such ledger row of the signed-in candidate.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_portal_consent_receipt(
    State(state): State<AppState>,
    session: PortalSession,
    Path(raw_id): Path<String>,
) -> Result<Json<ConsentReceipt>, ApiError> {
    let ctx = session.admit(&state).await?;
    let id = Uuid::parse_str(&raw_id)
        .map(ConsentId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let mut tx = ctx.tenant_tx(PortalAccess::Read).await?;
    let receipt = consents::receipt(&mut tx, &ctx.principal, id, public_origin(&state)).await?;
    tx.commit().await?;
    Ok(Json(receipt_body(
        receipt.ok_or(ApiError::NotFound)?,
        ctx.principal.proof.is_phone(),
    )))
}

#[cfg(test)]
mod redeem_error_tests {
    use super::*;

    #[test]
    fn a_failed_redemption_commit_asks_for_a_new_link() {
        let lost = DbError::Unavailable(sqlx::Error::PoolTimedOut);
        let err = redeem_error(RedeemError::CommitFailed(lost));
        assert!(matches!(err, ApiError::PortalLinkConsumed(_)), "{err:?}");
        let before_commit = redeem_error(RedeemError::Database(DbError::LockTimeout));
        assert!(
            !matches!(before_commit, ApiError::PortalLinkConsumed(_)),
            "a rollback before the commit leaves the link usable"
        );
    }
}
