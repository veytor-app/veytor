//! Confirming a Fast Apply application through its email link (career-site-and-fast-apply §7.6).
//!
//! The routes are public: they take a confirmation session cookie, or a privacy portal session
//! that an email link opened, and never a key. A session lists and confirms only what was made
//! under the email it proved.

use ats_core::auth::link_token::LinkToken;
use ats_core::country_packs::CountryPackRegistry;
use ats_core::country_packs::privacy::Purpose;
use ats_core::fast_apply::DocumentContentKind;
use ats_core::fast_apply::confirmation::{ConfirmError, Confirmation, Confirming, ConsentResult};
use ats_core::fast_apply::session::{self, EmailProof, Listing, RedeemError};
use ats_core::ids::ApplicationSubmissionId;
use ats_core::jobs::DisqualifyingAnswer;
use ats_core::privacy::audit::TraceId;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, HeaderMap, HeaderValue, SET_COOKIE};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::portal::{
    admit_portal_request, confirmation_cookie, confirmation_token, portal_token,
};
use crate::error::{ApiError, ApiJson, ProblemDetails};
use crate::fast_apply_contract::{
    ApplicationConfirmation, ApplicationConfirmationToken, ApplicationConsentOutcome,
    ApplicationConsentPurpose, ApplicationFileType, KnockoutAnswerValue, SubmittedKnockoutAnswer,
    UnconfirmedSubmission, UnconfirmedSubmissionDocument, UnconfirmedSubmissionJob,
    UnconfirmedSubmissions,
};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::portal::NoAuthorization;

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The credentials the request presents, the application's own session first.
fn proofs(headers: &HeaderMap) -> impl Iterator<Item = EmailProof> {
    [
        confirmation_token(headers).map(EmailProof::Confirmation),
        portal_token(headers).map(EmailProof::Portal),
    ]
    .into_iter()
    .flatten()
}

fn purpose(purpose: Purpose) -> Option<ApplicationConsentPurpose> {
    match purpose {
        Purpose::AiScoring => Some(ApplicationConsentPurpose::AiScoring),
        Purpose::TalentPool => Some(ApplicationConsentPurpose::TalentPool),
        // The application form offers no other purpose.
        _ => None,
    }
}

/// The body of a confirmation, by link or by code.
pub(crate) fn confirmed(confirmation: Confirmation) -> ApplicationConfirmation {
    ApplicationConfirmation {
        confirmed_at: confirmation.confirmed_at.to_string(),
        consent: match confirmation.consent {
            ConsentResult::Granted => ApplicationConsentOutcome::Granted,
            ConsentResult::NoneTicked => ApplicationConsentOutcome::NoneTicked,
            ConsentResult::NotRecorded => ApplicationConsentOutcome::NotRecorded,
            ConsentResult::PortalOnly => ApplicationConsentOutcome::PortalOnly,
        },
        granted: confirmation
            .granted
            .into_iter()
            .filter_map(purpose)
            .collect(),
    }
}

/// Open the session of an application's confirmation link. It confirms nothing.
#[utoipa::path(
    post,
    path = "/v1/portal/application-confirmations",
    tag = "fast-apply",
    operation_id = "redeemApplicationConfirmation",
    request_body = ApplicationConfirmationToken,
    responses(
        (status = 200, description = "The confirmation session is open. Nothing is confirmed.", headers(("Set-Cookie" = String, description = "The `__Host-veytor_confirmation` session cookie. Also clears `__Host-talvoro_confirmation` of 1.0.0."))),
        (status = 400, description = "Invalid Token: the link is unknown, expired, or used.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin. The link still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn redeem_application_confirmation(
    State(state): State<AppState>,
    _: NoAuthorization,
    ApiJson(request): ApiJson<ApplicationConfirmationToken>,
) -> Result<Response, ApiError> {
    let token = LinkToken::parse(&request.token).ok_or(ApiError::InvalidToken)?;
    let _admission = admit_portal_request(&state).await?;
    let session = session::redeem(&state.pool, &token, state.clock.as_ref())
        .await
        .map_err(|error| match error {
            RedeemError::InvalidToken => ApiError::InvalidToken,
            RedeemError::Db(error) => error.into(),
        })?;
    let mut response = StatusCode::OK.into_response();
    for cookie in confirmation_cookie(&session) {
        response.headers_mut().append(SET_COOKIE, cookie);
    }
    Ok(no_store(response))
}

fn listed(listing: Listing) -> UnconfirmedSubmissions {
    UnconfirmedSubmissions {
        linked_submission_id: listing.linked.map(|id| id.as_uuid()),
        items: listing
            .items
            .into_iter()
            .map(|item| UnconfirmedSubmission {
                id: item.id.as_uuid(),
                reference: item.reference,
                job: item.job.map(|(id, title)| UnconfirmedSubmissionJob {
                    id: id.as_uuid(),
                    title,
                }),
                created_at: item.created_at.to_string(),
                document: UnconfirmedSubmissionDocument {
                    file_name: item.file_name,
                    content_kind: match item.content_kind {
                        DocumentContentKind::Pdf => ApplicationFileType::Pdf,
                        DocumentContentKind::Docx => ApplicationFileType::Docx,
                        DocumentContentKind::Jpeg => ApplicationFileType::Jpeg,
                        DocumentContentKind::Png => ApplicationFileType::Png,
                    },
                },
                knockout_answers: item
                    .answers
                    .into_iter()
                    .map(|answer| SubmittedKnockoutAnswer {
                        question: answer.question,
                        answer: match answer.answer {
                            DisqualifyingAnswer::Yes => KnockoutAnswerValue::Yes,
                            DisqualifyingAnswer::No => KnockoutAnswerValue::No,
                        },
                    })
                    .collect(),
                pending_purposes: item
                    .pending_consents
                    .iter()
                    .filter_map(|pending| purpose(pending.purpose))
                    .collect(),
            })
            .collect(),
    }
}

/// List the applications waiting for confirmation under the proven email.
#[utoipa::path(
    get,
    path = "/v1/portal/application-submissions",
    tag = "fast-apply",
    operation_id = "listApplicationSubmissions",
    description = "Requires a confirmation session, or a portal session opened by an email link.",
    responses(
        (status = 200, description = "The unconfirmed submissions, newest first.", body = UnconfirmedSubmissions),
        (status = 401, description = "Unauthenticated: no such session, or it ended, or its candidate no longer holds the proven email.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_application_submissions(
    State(state): State<AppState>,
    _: NoAuthorization,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _admission = admit_portal_request(&state).await?;
    for proof in proofs(&headers) {
        let listing =
            session::list(&state.pool, &state.digest_keys, &proof, state.clock.now()).await?;
        if let Some(listing) = listing {
            return Ok(no_store(Json(listed(listing)).into_response()));
        }
    }
    Err(ApiError::Unauthenticated)
}

/// Confirm one application with the email it was made under.
#[utoipa::path(
    post,
    path = "/v1/portal/application-submissions/{submission_id}/confirmation",
    tag = "fast-apply",
    operation_id = "confirmApplicationSubmission",
    description = "Requires a confirmation session, or a portal session opened by an email link. Idempotent.",
    params(("submission_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Confirmed.", body = ApplicationConfirmation),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Unknown, older than 48 hours, or made under another email or unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "submission-cap, job-state-conflict or notice-changed. The submission is deleted.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. Nothing was done; retry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn confirm_application_submission(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    _: NoAuthorization,
    headers: HeaderMap,
    Path(submission_id): Path<String>,
) -> Result<Response, ApiError> {
    let _admission = admit_portal_request(&state).await?;
    if proofs(&headers).next().is_none() {
        return Err(ApiError::Unauthenticated);
    }
    let id = Uuid::parse_str(&submission_id)
        .map(ApplicationSubmissionId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let confirming = Confirming {
        pool: &state.pool,
        keys: &state.digest_keys,
        queue: state.stage_entry_queue().await?,
        resumes: state.resume_queue().await?,
        clock: state.clock.as_ref(),
        trace_id: TraceId::parse(trace_id(&request_id)),
        privacy_profile: CountryPackRegistry::privacy_profile,
    };
    let mut refusal = ApiError::Unauthenticated;
    for proof in proofs(&headers) {
        match confirming.by_email(&proof, id).await {
            Ok(confirmation) => {
                state.live.notify_poll();
                let body = confirmed(confirmation);
                return Ok(no_store(Json(body).into_response()));
            }
            // The other credential may prove the email of this submission.
            Err(ConfirmError::Unauthenticated) => {}
            Err(ConfirmError::NotFound) => refusal = ApiError::NotFound,
            Err(ConfirmError::SubmissionCap) => return Err(ApiError::SubmissionCap),
            Err(ConfirmError::JobState(status)) => {
                return Err(ApiError::JobStateConflict { status });
            }
            Err(ConfirmError::UnitArchived) => return Err(ApiError::JobNotAccepting),
            Err(ConfirmError::NoticeChanged) => return Err(ApiError::NoticeChanged),
            Err(ConfirmError::Db(error)) => return Err(error.into()),
        }
    }
    Err(refusal)
}
