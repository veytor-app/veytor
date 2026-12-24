//! The candidate offer page (offers spec §7.6). Public: the link's token is the only
//! credential, and every refusal is the same `invalid-token` body.

use ats_core::jobs::JobLanguage;
use ats_core::offers::OfferStatus;
use ats_core::offers::access::{self, Current, Keys};
use ats_core::offers::links::OfferLink;
use ats_core::portal::portal_path;
use axum::Json;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::error::{ApiError, ProblemDetails};
use crate::offer_contract::{
    CurrentOffer, ExpiredOfferState, OfferState, OfferStateDisclosure, OfferStateLetter,
    OfferStateNotice, OfferStateTerms,
};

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
    let body = match current {
        Current::Expired(offer) => CurrentOffer::Expired(ExpiredOfferState {
            notice: notice(&state, &offer.organization_slug),
            organization_name: offer.organization_name,
            language: language(offer.language),
            expired: true,
            expires_at: offer.expires_at.to_string(),
        }),
        Current::Open(offer) => CurrentOffer::Open(Box::new(OfferState {
            notice: notice(&state, &offer.organization_slug),
            organization_name: offer.organization_name,
            business_unit_name: offer.business_unit_name,
            job_title: offer.job_title,
            language: language(offer.language),
            status: OfferStatus::SentToCandidate,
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
            answer: None,
            notified_by_email: offer.notified_by_email,
        })),
    };
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(body),
    )
        .into_response())
}
