//! Password reset by email (spec §7.4) and the signed-in user's password change (spec §7.3).
//!
//! A reset request answers `202` with the same empty body whatever the account: the lookup, the
//! token, and the email happen in a background task, so neither the body nor the response time
//! shows whether the organization or the address exists. Only the per-IP limit answers
//! differently (`429`), and it does not depend on the account either.
//!
//! Security events (spec §4) are logged at `info` with IDs only: never a slug, an email, or a
//! token.

use ats_core::auth::link_token::LinkToken;
use ats_core::auth::mcp_keys;
use ats_core::auth::password::Verification;
use ats_core::auth::password_reset::{self, ConfirmError, RESET_PATH, ResetThrottle};
use ats_core::auth::sessions::SessionPrincipal;
use ats_core::auth::throttle::Reservation;
use ats_core::auth::throttle::{AttemptKeys, LoginThrottle};
use ats_core::auth::validate;
use ats_core::country_packs::NoticeLocale;
use ats_core::db::DbError;
use ats_core::gate_proposals;
use ats_core::privacy::audit::{Actor, TraceId};
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use axum::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::{AuthContext, ClientIp};
use crate::emails;
use crate::error::{ApiError, ApiJson, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::countries::NoticeLocaleName;
use crate::routes::team::{database_error, invalid_field};

/// A password reset request.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordResetRequest {
    /// The organization's slug, as the user types it.
    pub organization_slug: String,
    /// Compared case-insensitively after trimming.
    pub email: String,
    /// The language of the email: the one of the interface that sends the request. Default
    /// `en-US`.
    #[serde(default)]
    #[schema(value_type = Option<NoticeLocaleName>)]
    pub locale: Option<NoticeLocale>,
}

impl std::fmt::Debug for PasswordResetRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PasswordResetRequest([REDACTED])")
    }
}

/// A new password set with a reset link.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordResetConfirmation {
    /// From the link's fragment.
    pub token: String,
    /// 12 to 128 characters, not trimmed, not the email address.
    pub new_password: String,
}

impl std::fmt::Debug for PasswordResetConfirmation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PasswordResetConfirmation([REDACTED])")
    }
}

/// A password change by the signed-in user.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordChange {
    pub current_password: String,
    /// 12 to 128 characters, not trimmed, not the email address.
    pub new_password: String,
}

impl std::fmt::Debug for PasswordChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PasswordChange([REDACTED])")
    }
}

/// Request a password reset link.
///
/// When the organization has an active user with this email, a single-use link to
/// `/auth/reset-password` that works for one hour is emailed, and any earlier link stops
/// working. At most 3 links per organization and email per hour. The response is the same
/// `202` in every case. The request must carry `Origin` equal to the public origin.
#[utoipa::path(
    post,
    path = "/v1/auth/password-reset",
    tag = "auth",
    operation_id = "requestPasswordReset",
    request_body = PasswordResetRequest,
    responses(
        (status = 202, description = "Accepted. The same empty response whether or not the account exists."),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Code: `email.invalid`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (
            status = 429,
            description = "Rate Limited: too many reset requests from this address (20 per hour).",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets.")),
        ),
    ),
)]
pub async fn request_password_reset(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(client_ip): ClientIp,
    ApiJson(request): ApiJson<PasswordResetRequest>,
) -> Result<StatusCode, ApiError> {
    let trace_id = trace_id(&request_id).to_owned();
    let email = validate::email(&request.email).map_err(|reason| {
        ApiError::Validation(vec![invalid_field(
            "/email",
            "email",
            reason,
            "The email address",
        )])
    })?;
    let now = state.clock.now();
    if let Err(retry_after) = ResetThrottle::new(state.pool.clone())
        .take_ip(client_ip, now)
        .await?
    {
        tracing::info!(
            event = "auth.password_reset.rate_limited",
            outcome = "rate_limited",
            limit = "ip",
            retry_after_secs = retry_after.as_secs(),
            trace_id,
            "security event"
        );
        return Err(ApiError::RateLimited { retry_after });
    }
    let (Some(sender), Some(origin)) = (state.email.clone(), state.auth.public_origin.clone())
    else {
        tracing::warn!(
            event = "auth.password_reset.requested",
            outcome = "email_not_configured",
            trace_id,
            "security event"
        );
        return Ok(StatusCode::ACCEPTED);
    };
    let pool = state.pool.clone();
    let lock_timeout = state.lock_timeout;
    let slug = request.organization_slug;
    let locale = request.locale.unwrap_or(NoticeLocale::EnUs);
    state.background.spawn(async move {
        let link = match password_reset::prepare(&pool, &slug, &email, now, lock_timeout).await {
            Ok(Some(link)) => link,
            Ok(None) => {
                tracing::info!(
                    event = "auth.password_reset.requested",
                    outcome = "not_sent",
                    trace_id,
                    "security event"
                );
                return;
            }
            Err(err) => {
                tracing::error!(
                    event = "auth.password_reset.requested",
                    outcome = "database_error",
                    error = %err,
                    trace_id,
                    "security event"
                );
                return;
            }
        };
        let url = link.token.link(&origin, RESET_PATH);
        let sent = match emails::password_reset(&emails::PasswordReset {
            user_id: link.user_id,
            to: &link.email,
            display_name: &link.display_name,
            organization_name: &link.organization_name,
            link: &url,
            sent_at: now,
            issuance_id: uuid::Uuid::new_v4(),
            locale,
        }) {
            Ok(email) => sender.send(email).await.map(|_| ()),
            Err(err) => Err(err),
        };
        match sent {
            Ok(()) => tracing::info!(
                event = "auth.password_reset.requested",
                outcome = "sent",
                organization_id = %link.organization_id,
                user_id = %link.user_id,
                trace_id,
                "security event"
            ),
            Err(err) => tracing::warn!(
                event = "auth.password_reset.requested",
                outcome = err.kind(),
                organization_id = %link.organization_id,
                user_id = %link.user_id,
                trace_id,
                "security event"
            ),
        }
    });
    Ok(StatusCode::ACCEPTED)
}

/// Set a new password with a reset link.
///
/// The link works once. Every session of the user ends; the user is not signed in. The request
/// must carry `Origin` equal to the public origin.
#[utoipa::path(
    post,
    path = "/v1/auth/password-reset/confirm",
    tag = "auth",
    operation_id = "confirmPasswordReset",
    request_body = PasswordResetConfirmation,
    responses(
        (status = 204, description = "The password is set and every session of the user has ended."),
        (status = 400, description = "Invalid Token: the link is unknown, expired, used, or replaced by a newer one; it ended when another link confirmed a reset or the signed-in user changed the password; or its user is deactivated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin. Nothing changes and the link still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `new_password.too_short`, `new_password.too_long`, `new_password.equals_email`; or a field is missing, unknown, or of the wrong type. The link still works.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn confirm_password_reset(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ApiJson(request): ApiJson<PasswordResetConfirmation>,
) -> Result<StatusCode, ApiError> {
    let token = LinkToken::parse(&request.token).ok_or(ApiError::InvalidToken)?;
    let confirmed = password_reset::confirm(
        &state.pool,
        state.passwords.clone(),
        &token,
        Secret::new(request.new_password),
        state.clock.now(),
    )
    .await
    .map_err(|err| match err {
        ConfirmError::InvalidToken => ApiError::InvalidToken,
        ConfirmError::InvalidPassword(reason) => ApiError::Validation(vec![invalid_field(
            "/new_password",
            "new_password",
            reason,
            "The new password",
        )]),
        ConfirmError::Hashing => ApiError::internal(ConfirmError::Hashing),
        ConfirmError::Database(err) => err.into(),
    })?;
    tracing::info!(
        event = "auth.password_reset.confirmed",
        outcome = "success",
        organization_id = %confirmed.organization_id,
        user_id = %confirmed.user_id,
        sessions_ended = confirmed.sessions_ended,
        trace_id = trace_id(&request_id),
        "security event"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Reserves one password attempt of the signed-in user on the sign-in limits, before a route
/// verifies their current password. A success settles it with [`LoginThrottle::succeeded`].
pub(crate) async fn reserve_password_attempt(
    state: &AppState,
    session: &SessionPrincipal,
    organization_slug: &str,
    email: &str,
    client_ip: std::net::IpAddr,
    trace_id: &str,
) -> Result<Reservation, ApiError> {
    let keys = AttemptKeys::new(organization_slug, email, client_ip);
    match LoginThrottle::new(state.pool.clone())
        .reserve(keys, state.clock.now())
        .await?
    {
        Ok(reservation) => Ok(reservation),
        Err(throttled) => {
            tracing::info!(
                event = "auth.password.change_rate_limited",
                outcome = "rate_limited",
                limit = throttled.limit.as_str(),
                organization_id = %session.organization_id(),
                user_id = %session.user_id(),
                trace_id,
                "security event"
            );
            Err(ApiError::RateLimited {
                retry_after: throttled.retry_after,
            })
        }
    }
}

/// Change the password.
///
/// Needs the current password; a wrong one counts toward the sign-in limits of the user's
/// organization and email, and of the client address. Every other session of the user ends;
/// this one stays.
#[utoipa::path(
    post,
    path = "/v1/me/password",
    tag = "auth",
    operation_id = "changePassword",
    request_body = PasswordChange,
    responses(
        (status = 204, description = "The password is changed; every other session of the user has ended."),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended; or Invalid Credentials: the current password is wrong.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the request is authenticated by an API key, which never changes its creator's password; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `new_password.too_short`, `new_password.too_long`, `new_password.equals_email`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (
            status = 429,
            description = "Rate Limited: too many failed attempts for this account or from this address. The password was not checked.",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets.")),
        ),
        (
            status = 503,
            description = "Service Unavailable: a lock the change needs was not granted within the lock timeout. Nothing was written and the failed attempt stays counted; repeat the request.",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds to wait before repeating the request.")),
        ),
    ),
)]
pub async fn change_password(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(client_ip): ClientIp,
    ctx: AuthContext,
    ApiJson(request): ApiJson<PasswordChange>,
) -> Result<StatusCode, ApiError> {
    let trace_id = trace_id(&request_id);
    // Self-service writes need a user session (§7.3): an API key gets `403` and changes
    // nothing, whoever created it.
    let session = ctx.session().ok_or(ApiError::Forbidden)?.clone();
    let mut tx = ctx.tenant_tx().await?;
    let organization = repo::organizations::current(&mut tx)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let user = repo::users::get(&mut tx, session.user_id())
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let stored = repo::users::password_hash(&mut tx, session.user_id())
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    tx.commit().await?;
    validate::new_password(&request.new_password, &user.email).map_err(|reason| {
        ApiError::Validation(vec![invalid_field(
            "/new_password",
            "new_password",
            reason,
            "The new password",
        )])
    })?;

    let reservation = reserve_password_attempt(
        &state,
        &session,
        &organization.slug,
        &user.email,
        client_ip,
        trace_id,
    )
    .await?;
    let passwords = state.passwords.clone();
    let current = Secret::new(request.current_password);
    let new_password = Secret::new(request.new_password);
    let stored_for_verify = stored.clone();
    let (verification, hash) = tokio::task::spawn_blocking(move || {
        let verification: Verification =
            passwords.verify(current.expose(), stored_for_verify.as_deref());
        let hash = verification
            .matched
            .then(|| passwords.hash(new_password.expose()));
        (verification, hash)
    })
    .await
    .map_err(ApiError::internal)?;
    if !verification.matched {
        tracing::info!(
            event = "auth.password.changed",
            outcome = "failure",
            organization_id = %session.organization_id(),
            user_id = %session.user_id(),
            trace_id,
            "security event"
        );
        return Err(ApiError::InvalidCredentials);
    }
    let hash = hash
        .expect("hashed when the current password matched")
        .map_err(ApiError::internal)?;
    // One guarded write: under the user row lock sign-in takes, re-read the stored hash and
    // the status, and lock this session and read it too, before the new hash is written. A
    // reset confirmation in flight holds the same lock, so this waits for it and then sees
    // its hash; a deactivation or the end of this session committed since the verification
    // is seen the same way. Any refusal answers as a wrong current password, writes nothing,
    // and leaves the throttle reservation counted.
    //
    // The transaction is guarded (ADR 0007 §1): `READ COMMITTED`, so a database default of
    // `REPEATABLE READ` cannot fail a locked read with a serialization error, and a bounded
    // `lock_timeout`, so a lock held for long answers the retryable `503` and writes nothing.
    let lock_timeout = state.lock_timeout;
    let mut tx = ctx.guarded_tx(lock_timeout).await?;
    let locked_write = guarded_checks(
        &mut tx,
        &state,
        &session,
        stored.as_deref(),
        TraceId::parse(trace_id),
    )
    .await;
    let may_write = locked_write.map_err(|error| database_error(error, lock_timeout))?;
    if !may_write {
        tracing::info!(
            event = "auth.password.changed",
            outcome = "failure",
            organization_id = %session.organization_id(),
            user_id = %session.user_id(),
            trace_id,
            "security event"
        );
        return Err(ApiError::InvalidCredentials);
    }
    repo::users::set_password_hash(&mut tx, session.user_id(), &hash)
        .await
        .map_err(|error| database_error(error, lock_timeout))?;
    // A link requested before the change must not set the password again.
    repo::password_resets::delete_unused(&mut tx, session.user_id())
        .await
        .map_err(|error| database_error(error, lock_timeout))?;
    let sessions_ended = repo::sessions::revoke_for_user(
        &mut tx,
        session.user_id(),
        Some(session.session_id()),
        state.clock.now(),
    )
    .await
    .map_err(|error| database_error(error, lock_timeout))?;
    // Proposal rows come after session rows in the lock order (ADR 0020 B1).
    gate_proposals::cancel_for_user_keys(&mut tx, session.user_id(), state.clock.now())
        .await
        .map_err(|error| database_error(error, lock_timeout))?;
    tx.commit()
        .await
        .map_err(|error| database_error(error, lock_timeout))?;
    LoginThrottle::new(state.pool.clone())
        .succeeded(reservation)
        .await?;
    tracing::info!(
        event = "auth.password.changed",
        outcome = "success",
        organization_id = %session.organization_id(),
        user_id = %session.user_id(),
        sessions_ended,
        trace_id,
        "security event"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// The locks and rechecks of the password change's write, in lock order: the authorization lock
/// first (ADR 0014 A1), then the user row, then this session's row. `true` when the stored hash
/// is the verified one, the user is active, and the session is the user's own and neither
/// revoked nor past its idle or absolute expiry at the clock reading taken after its lock was
/// granted, so a wait for a lock cannot carry the write past the session's end.
async fn guarded_checks(
    tx: &mut TenantTx,
    state: &AppState,
    session: &SessionPrincipal,
    verified: Option<&str>,
    mcp_trace_id: Option<TraceId>,
) -> Result<bool, DbError> {
    // Two sessions changing the password concurrently: the second waits here, then its
    // rechecks refuse it.
    repo::authorization::lock_user(tx, session.user_id()).await?;
    // Every MCP key of the user goes with their other sessions. Key rows come before the
    // `users` row in the lock order (ADR 0020 B1); a refused change rolls the revocation back.
    mcp_keys::revoke_all_for_user(
        tx,
        session.user_id(),
        Actor::User(session.user_id()),
        mcp_trace_id,
        state.clock.now(),
    )
    .await?;
    let locked = repo::users::lock_for_sign_in(tx, session.user_id()).await?;
    if !repo::users::may_change_password(verified, locked.as_ref()) {
        return Ok(false);
    }
    let times = repo::sessions::lock_times(tx, session.session_id()).await?;
    let now = state.clock.now();
    Ok(times
        .is_some_and(|times| times.user_id == session.user_id() && !times.revoked_or_expired(now)))
}
