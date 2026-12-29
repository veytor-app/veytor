//! Sign-in to the privacy portal by one-time phone code (ADR 0010 section 5, consent spec §7.3).
//!
//! `POST /v1/portal/codes` answers the same `202` with a token of the same shape whether or not
//! the organization exists, any candidate holds the number, or the request is throttled; the
//! sending runs after the response. `POST /v1/portal/codes/verify` answers one `422 code.invalid`
//! for every failure. A number held in several units gets a list of units and a selection token
//! for each, redeemed by `POST /v1/portal/codes/select`.

use std::fmt;
use std::sync::Arc;

use crate::error::Query;
use ats_core::auth::link_token::LinkToken;
use ats_core::auth::validate::normalize_slug;
use ats_core::candidates::identity::{ProofKind, normalize_phone};
use ats_core::country_packs::{CountryCode, CountryPackRegistry, NoticeLocale};
use ats_core::fast_apply::confirmation::phone::ByCode;
use ats_core::fast_apply::confirmation::{ConfirmError, Confirming};
use ats_core::identity::challenge::{Issued, SignInRequest, issue_sign_in, organization_by_slug};
use ats_core::identity::send::{Sender, deliver};
use ats_core::identity::verify::{self, Opened, Verified};
use ats_core::portal::PortalAccess;
use ats_core::portal::overview;
use ats_core::privacy::audit::TraceId;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::auth::portal::{admit_portal_request, portal_cookie};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::fast_apply_contract::ApplicationConfirmation;
use crate::request_id::RequestId;
use crate::routes::application_submissions::confirmed;
use crate::routes::auth::trace_id;
use crate::routes::portal::{NoAuthorization, PortalMe, portal_me, public_origin};

/// A request for a sign-in code.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalCodeRequest {
    /// The organization's slug, from the portal's address.
    pub organization_slug: String,
    /// The number, in international form (`+`, country code, number) or national form with
    /// `phone_country_code`.
    pub phone: String,
    /// The ISO 3166-1 alpha-2 country of a national number.
    #[serde(default)]
    pub phone_country_code: Option<String>,
    /// The language of the message: `en-US` (default) or `pt-BR`.
    #[serde(default)]
    pub locale: Option<String>,
}

impl fmt::Debug for PortalCodeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalCodeRequest([REDACTED])")
    }
}

/// The answer to a code request: the same shape for every request.
#[derive(Serialize, ToSchema)]
pub struct PortalCodeAccepted {
    /// 32 random bytes, base64url. Send it with the code to `POST /v1/portal/codes/verify`.
    pub challenge_token: String,
}

impl fmt::Debug for PortalCodeAccepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalCodeAccepted([REDACTED])")
    }
}

/// A code to check.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalCodeVerifyRequest {
    pub challenge_token: String,
    /// The 6 digits that were sent.
    pub code: String,
}

impl fmt::Debug for PortalCodeVerifyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalCodeVerifyRequest([REDACTED])")
    }
}

/// The handle of a recovery link and the code of the same message.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalCodeRecoverRequest {
    /// The handle in the fragment of the recovery link.
    pub handle: String,
    /// The 6 digits that were sent with the link.
    pub code: String,
}

impl fmt::Debug for PortalCodeRecoverRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalCodeRecoverRequest([REDACTED])")
    }
}

/// A selection token to redeem.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalCodeSelectRequest {
    pub selection_token: String,
}

impl fmt::Debug for PortalCodeSelectRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalCodeSelectRequest([REDACTED])")
    }
}

/// One unit that holds the number.
#[derive(Serialize, ToSchema)]
pub struct PortalUnitChoice {
    pub business_unit_name: String,
    /// Single use, valid for 10 minutes.
    pub selection_token: String,
}

/// The units that hold a verified number; no session is open yet.
#[derive(Serialize, ToSchema)]
pub struct PortalCodeUnits {
    pub units: Vec<PortalUnitChoice>,
}

impl fmt::Debug for PortalCodeUnits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortalCodeUnits([REDACTED])")
    }
}

/// What a verified code answers.
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum PortalCodeVerified {
    /// One candidate holds the number: signed in.
    Me(Box<PortalMe>),
    /// Several units hold the number: choose one.
    Units(PortalCodeUnits),
    /// The code of an application: it is confirmed, and no portal session opens.
    Application(ApplicationConfirmation),
}

/// What the portal may offer without signing in. Organization-level facts, never data about
/// anyone: they read configuration only, no counter and no lane.
#[derive(Serialize, ToSchema)]
pub struct PortalCapabilities {
    /// The organization has a code channel: the portal offers "Text me a code".
    pub phone_sign_in: bool,
    /// The organization has a code channel: the career site's form offers the phone as a key.
    pub phone_form: bool,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct CapabilitiesQuery {
    pub organization_slug: String,
}

fn code_invalid() -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(
        "/code",
        "code.invalid",
        "The code is not valid.",
    )])
}

/// Which public portal flags an organization has. An unknown slug answers both `false`.
///
/// Both flags are `true` exactly when the organization has a code channel. They read no counter,
/// so a spent allowance never changes them and they cannot tell anyone whether a number is held.
#[utoipa::path(
    get,
    path = "/v1/portal/capabilities",
    tag = "portal",
    operation_id = "getPortalCapabilities",
    params(CapabilitiesQuery),
    responses(
        (status = 200, description = "The flags.", body = PortalCapabilities),
        (status = 422, description = "Validation Failed: `organization_slug` is missing.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_portal_capabilities(
    _: NoAuthorization,
    State(state): State<AppState>,
    Query(query): Query<CapabilitiesQuery>,
) -> Result<Response, ApiError> {
    let slug = normalize_slug(&query.organization_slug);
    let configured = match organization_by_slug(&state.pool, &slug).await? {
        Some(organization) => state.extensions.code_channel.is_configured(organization),
        None => false,
    };
    let mut response = Json(PortalCapabilities {
        phone_sign_in: configured,
        phone_form: configured,
    })
    .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Request a one-time sign-in code for a phone number.
///
/// Always the same `202` with a `challenge_token` of the same shape: for an unknown organization,
/// a number nobody holds, a number held in several units, and a request over a limit. The code is
/// sent after the response, once, to a number that a candidate of the organization holds. The
/// request must carry `Origin` equal to the public origin.
#[utoipa::path(
    post,
    path = "/v1/portal/codes",
    tag = "portal",
    operation_id = "requestPortalCode",
    request_body = PortalCodeRequest,
    responses(
        (status = 202, description = "Accepted. The same shape whether or not a candidate holds the number.", body = PortalCodeAccepted),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, which no portal request may.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `phone.invalid_format`, `phone.country_required`, `locale.invalid`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: too many portal requests are in progress. Nothing was done; retry later.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn request_portal_code(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(client_ip): ClientIp,
    _: NoAuthorization,
    ApiJson(request): ApiJson<PortalCodeRequest>,
) -> Result<Response, ApiError> {
    let trace = trace_id(&request_id).to_owned();
    let country = request
        .phone_country_code
        .as_deref()
        .map(|code| {
            CountryCode::parse(code).ok_or_else(|| {
                ApiError::Validation(vec![FieldError::with_code(
                    "/phone_country_code",
                    "phone_country_code.invalid",
                    "The phone country code is not a supported country.",
                )])
            })
        })
        .transpose()?;
    let phone = normalize_phone(&request.phone, country).map_err(|err| {
        ApiError::Validation(vec![FieldError::with_code(
            "/phone",
            err.code(),
            "The phone number is not valid.",
        )])
    })?;
    let locale = match request.locale.as_deref() {
        None => NoticeLocale::EnUs,
        Some(value) => NoticeLocale::parse(value).ok_or_else(|| {
            ApiError::Validation(vec![FieldError::with_code(
                "/locale",
                "locale.invalid",
                "The locale is not supported.",
            )])
        })?,
    };
    let _admission = admit_portal_request(&state).await?;
    let now = state.clock.now();
    // Over the per-IP limit the answer is still the same `202` with a token that names no row
    // (ADR 0010 section 5): a limit never tells the caller apart.
    let over_limit = ats_core::portal::throttle::PortalLinkThrottle::new(state.pool.clone())
        .take_ip(client_ip, now)
        .await?
        .is_err();
    let token = if over_limit {
        Issued::Decoy {
            token: LinkToken::generate(),
        }
    } else {
        let slug = normalize_slug(&request.organization_slug);
        let organization = organization_by_slug(&state.pool, &slug).await?;
        let configured = organization
            .is_some_and(|organization| state.extensions.code_channel.is_configured(organization));
        match organization.filter(|_| configured) {
            Some(organization) => {
                let digest =
                    state
                        .digest_keys
                        .proof_key_digest(organization, ProofKind::Phone, &phone);
                issue_sign_in(
                    &state.pool,
                    SignInRequest {
                        organization,
                        digest,
                        locale,
                        now,
                    },
                )
                .await?
            }
            None => Issued::Decoy {
                token: LinkToken::generate(),
            },
        }
    };
    if let Issued::Stored { challenge_id, .. } = &token {
        spawn_delivery(&state, *challenge_id, trace);
    }
    let mut response = (
        StatusCode::ACCEPTED,
        Json(PortalCodeAccepted {
            challenge_token: token.token().expose().to_owned(),
        }),
    )
        .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Runs the sending job after the response. It carries the challenge ID and nothing else.
pub(crate) fn spawn_delivery(state: &AppState, challenge_id: uuid::Uuid, trace: String) {
    let pool = state.pool.clone();
    let keys = state.digest_keys.clone();
    let channel = Arc::clone(&state.extensions.code_channel);
    let clock = Arc::clone(&state.clock);
    let origin = public_origin(state).to_owned();
    state.background.spawn_delivery(async move {
        let submissions = ats_core::fast_apply::codes::SubmissionContacts::new(pool.clone());
        let sender = Sender {
            keys: &keys,
            channel: channel.as_ref(),
            clock: clock.as_ref(),
            origin: &origin,
            submissions: &submissions,
        };
        let outcome = deliver(&pool, &sender, challenge_id).await;
        match &outcome {
            Ok(delivered) => tracing::info!(
                event = "portal.code.delivery",
                outcome = ?delivered,
                trace_id = trace,
                "security event"
            ),
            Err(err) => tracing::error!(
                event = "portal.code.delivery",
                outcome = "database_error",
                error = %err,
                trace_id = trace,
                "security event"
            ),
        }
        matches!(
            outcome,
            Ok(ats_core::identity::send::Delivered::Sent
                | ats_core::identity::send::Delivered::NotSent)
        )
    });
}

/// Check a sign-in code.
///
/// A correct code for a number that one candidate holds opens a portal session and sets the
/// `__Host-veytor_portal` cookie. For a number held in several units it opens none and lists the
/// units, each with a selection token. Every failure is the same `422 code.invalid`: a wrong,
/// expired, used, exhausted, revoked, throttled or unknown code, and one that was never sent.
#[utoipa::path(
    post,
    path = "/v1/portal/codes/verify",
    tag = "portal",
    operation_id = "verifyPortalCode",
    request_body = PortalCodeVerifyRequest,
    responses(
        (
            status = 200,
            description = "Signed in (the overview, with the cookie), the units to choose from, or the confirmation of an application (no cookie).",
            body = PortalCodeVerified,
            headers(("Set-Cookie" = String, description = "The `__Host-veytor_portal` session cookie, when signed in, and the clear of `__Host-talvoro_portal` of 1.0.0.")),
        ),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, which no portal request may.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "submission-cap or job-state-conflict, for the code of an application. The submission is deleted.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Code: `code.invalid`, for every code that does not open a session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. No cookie is set; request a new code.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn verify_portal_code(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    _: NoAuthorization,
    ApiJson(request): ApiJson<PortalCodeVerifyRequest>,
) -> Result<Response, ApiError> {
    let trace = trace_id(&request_id).to_owned();
    let _admission = admit_portal_request(&state).await?;
    // A token of the wrong shape is a token that names no row: the same work and the same answer.
    let token = LinkToken::parse(&request.challenge_token).unwrap_or_else(LinkToken::generate);
    let Some(challenge) = verify::prove(
        &state.pool,
        &state.digest_keys,
        &token,
        &request.code,
        false,
        state.clock.as_ref(),
    )
    .await?
    else {
        return Err(code_invalid());
    };
    let confirming = Confirming {
        pool: &state.pool,
        keys: &state.digest_keys,
        queue: state.stage_entry_queue().await?,
        resumes: state.resume_queue().await?,
        clock: state.clock.as_ref(),
        trace_id: TraceId::parse(&trace),
        privacy_profile: CountryPackRegistry::privacy_profile,
    };
    match confirming.by_code(challenge).await {
        Ok(ByCode::NotSubmission) => {}
        Ok(ByCode::Invalid) => return Err(code_invalid()),
        Ok(ByCode::Confirmed(confirmation)) => {
            state.live.notify_poll();
            let body = PortalCodeVerified::Application(confirmed(confirmation));
            let mut response = Json(body).into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return Ok(response);
        }
        Err(ConfirmError::SubmissionCap) => return Err(ApiError::SubmissionCap),
        Err(ConfirmError::JobState(status)) => return Err(ApiError::JobStateConflict { status }),
        Err(ConfirmError::UnitArchived) => return Err(ApiError::JobNotAccepting),
        // A talent pool submission is confirmed by email only, so no code finds one.
        Err(ConfirmError::NotFound | ConfirmError::Unauthenticated) => return Err(code_invalid()),
        Err(ConfirmError::NoticeChanged) => return Err(ApiError::NoticeChanged),
        Err(ConfirmError::Db(error)) => return Err(error.into()),
    }
    let verified = verify::finalize(
        &state.pool,
        &state.digest_keys,
        challenge,
        state.clock.as_ref(),
    )
    .await?;
    finish(&state, verified, &trace, code_invalid()).await
}

/// Check a recovery code.
///
/// The handle comes from the link of the recovery message (its fragment, never a query) and the
/// code from the same message. A correct pair opens a portal session on the one candidate the user
/// sent it for and sets the `__Host-veytor_portal` cookie; the number is never matched to other
/// units. Every failure is the same `422 code.invalid`, including an unknown handle, which charges
/// nothing.
#[utoipa::path(
    post,
    path = "/v1/portal/codes/recover",
    tag = "portal",
    operation_id = "recoverPortalCode",
    request_body = PortalCodeRecoverRequest,
    responses(
        (
            status = 200,
            description = "Signed in to the candidate's record, with the cookie.",
            body = PortalMe,
            headers(("Set-Cookie" = String, description = "The `__Host-veytor_portal` session cookie. Also clears `__Host-talvoro_portal` of 1.0.0.")),
        ),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, which no portal request may.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Code: `code.invalid`, for every pair that does not open a session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. No cookie is set; ask for a new code.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn recover_portal_code(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    _: NoAuthorization,
    ApiJson(request): ApiJson<PortalCodeRecoverRequest>,
) -> Result<Response, ApiError> {
    let trace = trace_id(&request_id).to_owned();
    let _admission = admit_portal_request(&state).await?;
    // A handle of the wrong shape names no row: the same work and the same answer.
    let handle = LinkToken::parse(&request.handle).unwrap_or_else(LinkToken::generate);
    let verified = verify::recover(
        &state.pool,
        &state.digest_keys,
        &handle,
        &request.code,
        state.clock.as_ref(),
    )
    .await?;
    finish(&state, verified, &trace, code_invalid()).await
}

/// Redeem the selection token of one unit.
#[utoipa::path(
    post,
    path = "/v1/portal/codes/select",
    tag = "portal",
    operation_id = "selectPortalCodeUnit",
    request_body = PortalCodeSelectRequest,
    responses(
        (
            status = 200,
            description = "Signed in to that unit's record.",
            body = PortalMe,
            headers(("Set-Cookie" = String, description = "The `__Host-veytor_portal` session cookie. Also clears `__Host-talvoro_portal` of 1.0.0.")),
        ),
        (status = 400, description = "Invalid Token: the token is unknown, expired or used, or its candidate no longer holds the number.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, which no portal request may.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. No cookie is set; request a new code.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn select_portal_code_unit(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    _: NoAuthorization,
    ApiJson(request): ApiJson<PortalCodeSelectRequest>,
) -> Result<Response, ApiError> {
    let trace = trace_id(&request_id).to_owned();
    let token = LinkToken::parse(&request.selection_token).ok_or(ApiError::InvalidToken)?;
    let _admission = admit_portal_request(&state).await?;
    let verified = verify::select(
        &state.pool,
        &state.digest_keys,
        &token,
        state.clock.as_ref(),
    )
    .await?;
    finish(&state, verified, &trace, ApiError::InvalidToken).await
}

async fn finish(
    state: &AppState,
    verified: Verified,
    trace: &str,
    refusal: ApiError,
) -> Result<Response, ApiError> {
    match verified {
        Verified::Invalid => Err(refusal),
        Verified::Select(choices) => {
            let mut response = Json(PortalCodeVerified::Units(PortalCodeUnits {
                units: choices
                    .into_iter()
                    .map(|choice| PortalUnitChoice {
                        business_unit_name: choice.business_unit_name,
                        selection_token: choice.token.expose().to_owned(),
                    })
                    .collect(),
            }))
            .into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(response)
        }
        Verified::Session(Opened { principal, token }) => {
            tracing::info!(
                event = "portal.signed_in",
                outcome = "success",
                method = "phone_code",
                organization_id = %principal.organization_id(),
                candidate_id = %principal.candidate_id,
                portal_session_id = %principal.session_id,
                trace_id = trace,
                "security event"
            );
            // The new session carries no cookie yet: open the transaction through the principal,
            // which revalidates the binding under the candidate lock, then load the overview.
            let mut tx = principal
                .begin(&state.pool, PortalAccess::Read, state.clock.as_ref())
                .await?
                .ok_or_else(|| {
                    ApiError::service_unavailable("the new portal session could not be opened")
                })?;
            let me = overview::overview(
                &mut tx,
                &principal,
                state.clock.now(),
                public_origin(state),
                None,
            )
            .await?
            .ok_or_else(|| {
                ApiError::service_unavailable("the new portal session could not be opened")
            })?;
            tx.commit().await?;
            let mut response = (
                StatusCode::OK,
                Json(PortalCodeVerified::Me(Box::new(portal_me(
                    me,
                    principal.session_id.to_string(),
                )))),
            )
                .into_response();
            let headers = response.headers_mut();
            for cookie in portal_cookie(&token) {
                headers.append(SET_COOKIE, cookie);
            }
            headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(response)
        }
    }
}
