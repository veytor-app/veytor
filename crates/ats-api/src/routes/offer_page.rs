//! The candidate offer page (offers spec §7.6). Public: the link's token is the only
//! credential, and every refusal is the same `invalid-token` body.

use ats_core::jobs::JobLanguage;
use ats_core::offers::access::{self, Current, Keys};
use ats_core::offers::answering::{self, AnswerError, Deps, Refusal, Signature};
use ats_core::offers::dispatch::DeclineReason;
use ats_core::offers::links::OfferLink;
use ats_core::portal::portal_path;
use ats_core::privacy::audit::TraceId;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::offer_contract::{
    AcceptOfferRequest, CurrentOffer, DeclineOfferRequest, ExpiredOfferState, OfferDeclineReason,
    OfferState, OfferStateAnswer, OfferStateDisclosure, OfferStateLetter, OfferStateNotice,
    OfferStateTerms,
};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;

/// The token of `Authorization: Offer <token>`, when its MAC holds. It reads nothing.
fn link(state: &AppState, headers: &HeaderMap) -> Result<OfferLink, ApiError> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Offer "))
        .and_then(|token| OfferLink::verify(&state.offer_link_key, token))
        .ok_or(ApiError::InvalidToken)
}

fn language(language: JobLanguage) -> String {
    match language {
        JobLanguage::EnUs => "en-US",
        JobLanguage::PtBr => "pt-BR",
    }
    .to_owned()
}

fn notice(state: &AppState, organization_slug: &str) -> OfferStateNotice {
    let origin = state.auth.public_origin.as_deref().unwrap_or_default();
    OfferStateNotice {
        privacy_portal_url: format!(
            "{}{}",
            origin.trim_end_matches('/'),
            portal_path(organization_slug)
        ),
    }
}

#[utoipa::path(
    get, path = "/v1/offers/current", tag = "offers", operation_id = "getCurrentOffer",
    description = "The offer of the link's token. Public. A phone-bound offer also needs the proof grant.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, from the link."), ("Offer-Proof" = Option<String>, Header, description = "The proof grant of a phone-bound offer.")),
    responses(
        (status = 200, description = "The offer, or its expired state.", body = CurrentOffer, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid-token: one body for every refusal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
pub async fn get_current_offer(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // The MAC first: a forged token costs no query.
    let link = link(&state, &headers)?;
    let now = state.clock.now();
    access::take_ip(&state.pool, ip, now)
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    access::take_offer(&state.pool, link, now)
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    let keys = Keys {
        link: &state.offer_link_key,
        digests: &state.digest_keys,
    };
    let current = access::current(
        &state.pool,
        &keys,
        link,
        state.lock_timeout,
        state.clock.as_ref(),
    )
    .await
    .map_err(|error| crate::routes::team::database_error(error, state.lock_timeout))?
    .ok_or(ApiError::InvalidToken)?;
    Ok(respond(&state, current))
}

fn respond(state: &AppState, current: Current) -> Response {
    let body = match current {
        Current::Expired(offer) => CurrentOffer::Expired(ExpiredOfferState {
            notice: notice(state, &offer.organization_slug),
            organization_name: offer.organization_name,
            language: language(offer.language),
            expired: true,
            expires_at: offer.expires_at.to_string(),
        }),
        Current::Open(offer) => CurrentOffer::Open(Box::new(OfferState {
            notice: notice(state, &offer.organization_slug),
            organization_name: offer.organization_name,
            business_unit_name: offer.business_unit_name,
            job_title: offer.job_title,
            language: language(offer.language),
            status: offer.status,
            letter: OfferStateLetter {
                text: offer.letter,
                sha256: offer.letter_sha256,
            },
            terms: OfferStateTerms {
                contract_type_label: offer.terms.contract_type_label,
                start_date: offer.terms.start_date,
                currency: offer.terms.currency,
                base_salary_cents: offer.terms.base_salary_cents,
                salary_period: offer.terms.salary_period,
                sign_on_bonus_cents: offer.terms.sign_on_bonus_cents,
                variable_pay_target_cents: offer.terms.variable_pay_target_cents,
                additional_terms: offer.terms.additional_terms,
            },
            expires_at: offer.expires_at.to_string(),
            expired: false,
            disclosure: OfferStateDisclosure {
                text: offer.disclosure.text.to_owned(),
                version: offer.disclosure.version,
                locale: offer.disclosure.locale.as_str().to_owned(),
                sha256: offer.disclosure.sha256_hex(),
            },
            answer: offer.answer.map(|answer| OfferStateAnswer {
                status: offer.status,
                answered_at: answer.at.to_string(),
                signature_name: answer.signature_name,
            }),
            notified_by_email: offer.notified_by_email,
        })),
    };
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(body),
    )
        .into_response()
}

/// Verifies the token's MAC, which costs no query, then counts the request.
async fn admit(
    state: &AppState,
    ip: std::net::IpAddr,
    headers: &HeaderMap,
) -> Result<OfferLink, ApiError> {
    let link = link(state, headers)?;
    let now = state.clock.now();
    access::take_ip(&state.pool, ip, now)
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    access::take_offer(&state.pool, link, now)
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    Ok(link)
}

async fn deps<'a>(
    state: &'a AppState,
    request_id: &Option<Extension<RequestId>>,
) -> Result<Deps<'a>, ApiError> {
    Ok(Deps {
        keys: Keys {
            link: &state.offer_link_key,
            digests: &state.digest_keys,
        },
        emails: state.offer_emails().await?,
        indexing: state.indexing().await?,
        onboarding: state.extensions.onboarding.as_ref(),
        stage_entry: state.stage_entry_queue().await?,
        trace_id: TraceId::parse(trace_id(request_id)),
        lock_timeout: state.lock_timeout,
        clock: state.clock.as_ref(),
    })
}

fn answer_error(error: AnswerError, lock_timeout: std::time::Duration) -> ApiError {
    match error {
        AnswerError::InvalidToken => ApiError::InvalidToken,
        AnswerError::Expired => ApiError::OfferExpired,
        AnswerError::Conflict => ApiError::OfferStateConflict {
            detail: "The offer can no longer be answered. Reload the page.",
        },
        AnswerError::Invalid(issues) => ApiError::Validation(
            issues
                .into_iter()
                .map(|issue| FieldError::with_code(issue.pointer, issue.code, issue.message))
                .collect(),
        ),
        AnswerError::Database(error) => crate::routes::team::database_error(error, lock_timeout),
    }
}

#[utoipa::path(
    post, path = "/v1/offers/current/accept", tag = "offers", operation_id = "acceptCurrentOffer",
    description = "Accepts the offer of the link's token. Public. Requires Origin. An identical retry of an accepted offer answers 200.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, from the link."), ("Offer-Proof" = Option<String>, Header, description = "The proof grant of a phone-bound offer.")),
    request_body = AcceptOfferRequest,
    responses(
        (status = 200, description = "Accepted.", body = OfferState, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Offer-expired or offer-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "A digest or version that is not current, no agreement, or the name's length.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
pub async fn accept_current_offer(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    request_id: Option<Extension<RequestId>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<AcceptOfferRequest>,
) -> Result<Response, ApiError> {
    let link = admit(&state, ip, &headers).await?;
    let signature = Signature {
        signature_name: body.signature_name,
        letter_sha256: body.letter_sha256,
        disclosure_version: body.disclosure_version,
        disclosure_sha256: body.disclosure_sha256,
        agrees: body.agree_to_electronic_signature,
        ip,
        user_agent: headers
            .get(USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    };
    let deps = deps(&state, &request_id).await?;
    let current = answering::accept(&state.pool, &deps, link, signature)
        .await
        .map_err(|error| answer_error(error, state.lock_timeout))?;
    Ok(respond(&state, current))
}

fn reason(reason: OfferDeclineReason) -> DeclineReason {
    match reason {
        OfferDeclineReason::Compensation => DeclineReason::Compensation,
        OfferDeclineReason::AcceptedOtherOffer => DeclineReason::AcceptedOtherOffer,
        OfferDeclineReason::RoleOrScope => DeclineReason::RoleOrScope,
        OfferDeclineReason::LocationOrRemote => DeclineReason::LocationOrRemote,
        OfferDeclineReason::StartDate => DeclineReason::StartDate,
        OfferDeclineReason::Personal => DeclineReason::Personal,
        OfferDeclineReason::Other => DeclineReason::Other,
    }
}

#[utoipa::path(
    post, path = "/v1/offers/current/decline", tag = "offers", operation_id = "declineCurrentOffer",
    description = "Declines the offer of the link's token. Public. Requires Origin.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, from the link."), ("Offer-Proof" = Option<String>, Header, description = "The proof grant of a phone-bound offer.")),
    request_body = DeclineOfferRequest,
    responses(
        (status = 200, description = "Declined.", body = OfferState, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Offer-expired or offer-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
pub async fn decline_current_offer(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    request_id: Option<Extension<RequestId>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<DeclineOfferRequest>,
) -> Result<Response, ApiError> {
    let link = admit(&state, ip, &headers).await?;
    let refusal = Refusal {
        reason: reason(body.reason),
        note: body.note,
    };
    let deps = deps(&state, &request_id).await?;
    let current = answering::decline(&state.pool, &deps, link, refusal)
        .await
        .map_err(|error| answer_error(error, state.lock_timeout))?;
    Ok(respond(&state, current))
}
