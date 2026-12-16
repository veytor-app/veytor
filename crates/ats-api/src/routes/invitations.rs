//! Invitations (spec §7.5): send, list, resend, and revoke them, and the two public routes a
//! person uses to look one up and accept it.
//!
//! An invitation link is `{PUBLIC_ORIGIN}/auth/accept-invitation#token=…`. Only the SHA-256 of
//! its token is stored, and the public routes take the token in the request body, never in a
//! query string (ADR 0003 §3). The email is sent while the invitation's transaction is open, so
//! an invitation exists exactly when its email was accepted by the sender; a durable job would
//! have to store the token itself.
//!
//! Security events (spec §4) are logged at `info` with IDs only: never an email or a token.

use ats_core::auth::OrgRole;
use ats_core::auth::invitations::{self, ACCEPT_PATH, AcceptError, AcceptField, Acceptance};
use ats_core::auth::link_token::LinkToken;
use ats_core::auth::permissions::OrgPermission;
use ats_core::auth::validate;
use ats_core::email::EmailSender;
use ats_core::ids::InvitationId;
use ats_core::repo;
use ats_core::repo::invitations::{Invitation, NewInvitation};
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, NoBearer, session_cookie};
use crate::emails;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::{OrgRoleName, load_me, trace_id};
use crate::routes::roles::{org_role, org_role_name};
use crate::routes::team::{
    MembershipBody, invalid_field, membership_bodies, path_id, resolve_memberships,
};

const EMAIL_IN_USE: &str = "A user of this organization already has this email address.";
const EMAIL_TAKEN_SINCE: &str =
    "A user of this organization has had this email address since the invitation was sent.";

/// An invitation to join the caller's organization. Never the token.
#[derive(Serialize, ToSchema)]
pub struct InvitationBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    // Personal data: never log it.
    pub email: String,
    pub org_role: OrgRoleName,
    /// The memberships the person gets on acceptance; empty for owners and admins.
    pub memberships: Vec<MembershipBody>,
    /// The user who sent it.
    #[schema(value_type = String, format = "uuid")]
    pub invited_by: Uuid,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// When the current link was sent.
    #[schema(format = "date-time")]
    pub sent_at: String,
    #[schema(format = "date-time")]
    pub expires_at: String,
    /// The link has expired; resending it gives a new one.
    pub expired: bool,
}

impl std::fmt::Debug for InvitationBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvitationBody")
            .field("id", &self.id)
            .field("email", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// Pending invitations.
#[derive(Debug, Serialize, ToSchema)]
pub struct InvitationList {
    /// Newest first. Expired ones are included, marked `expired`.
    pub invitations: Vec<InvitationBody>,
}

/// A new invitation.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInvitation {
    /// Trimmed and compared case-insensitively.
    pub email: String,
    /// Inviting an owner needs `owners.manage`.
    pub org_role: OrgRoleName,
    /// For `member` invitations: the business unit roles the person gets. Default none.
    #[serde(default)]
    pub memberships: Vec<MembershipBody>,
}

impl std::fmt::Debug for CreateInvitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CreateInvitation([REDACTED])")
    }
}

/// An invitation token, from the link's fragment.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InvitationLookup {
    pub token: String,
}

impl std::fmt::Debug for InvitationLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InvitationLookup([REDACTED])")
    }
}

/// What an invitation link is for.
#[derive(Serialize, ToSchema)]
pub struct InvitationPreviewBody {
    pub organization_name: String,
    pub organization_slug: String,
    // Personal data: never log it.
    pub email: String,
}

impl std::fmt::Debug for InvitationPreviewBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InvitationPreviewBody([REDACTED])")
    }
}

/// Accepting an invitation.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptInvitation {
    /// From the link's fragment.
    pub token: String,
    /// 1 to 120 characters after trimming.
    pub display_name: String,
    /// 12 to 128 characters, not trimmed, not the email address.
    pub password: String,
}

impl std::fmt::Debug for AcceptInvitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AcceptInvitation([REDACTED])")
    }
}

fn body(invitation: Invitation, now: Timestamp) -> InvitationBody {
    InvitationBody {
        id: invitation.id.as_uuid(),
        org_role: org_role_name(invitation.org_role),
        memberships: membership_bodies(&invitation.memberships),
        invited_by: invitation.invited_by.as_uuid(),
        created_at: invitation.created_at.to_string(),
        sent_at: invitation.sent_at.to_string(),
        expires_at: invitation.expires_at.to_string(),
        expired: invitation.expires_at <= now,
        email: invitation.email,
    }
}

fn caller_id(ctx: &AuthContext) -> ats_core::ids::UserId {
    // A signed-in user, or — unreachable while team writes are closed to keys until
    // S8a3 — an API key's creator, as audit metadata only (§7.5).
    ctx.responsible_user()
}

/// The sender and the public origin an invitation email needs. Without either, nothing can be
/// sent: `503`.
fn mail_setup(state: &AppState) -> Result<(&dyn EmailSender, &str), ApiError> {
    let sender = state
        .email
        .as_deref()
        .ok_or_else(|| ApiError::service_unavailable(ats_core::email::EmailError::NotConfigured))?;
    let origin =
        state.auth.public_origin.as_deref().ok_or_else(|| {
            ApiError::service_unavailable(ats_core::email::EmailError::NotConfigured)
        })?;
    Ok((sender, origin))
}

/// Sends the email of `invitation` with `token`, inside the transaction that stored it.
async fn send_invitation(
    state: &AppState,
    ctx: &AuthContext,
    tx: &mut TenantTx,
    invitation: &Invitation,
    token: &LinkToken,
) -> Result<(), ApiError> {
    let (sender, origin) = mail_setup(state)?;
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let inviter = repo::users::get(tx, caller_id(ctx))
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let link = token.link(origin, ACCEPT_PATH);
    let email = emails::invitation(&emails::Invitation {
        id: invitation.id,
        to: &invitation.email,
        organization_name: &organization.name,
        inviter_name: &inviter.display_name,
        link: &link,
        sent_at: invitation.sent_at,
        expires_at: invitation.expires_at,
    })
    .map_err(emails::send_error)?;
    sender.send(email).await.map_err(emails::send_error)?;
    Ok(())
}

/// Loads a pending invitation of the caller's organization (`404` otherwise), then checks
/// `users.manage`, and `owners.manage` for an owner invitation (`403`).
async fn managed_invitation(
    ctx: &AuthContext,
    tx: &mut TenantTx,
    raw_id: &str,
) -> Result<Invitation, ApiError> {
    let id = InvitationId::from_uuid(path_id(raw_id)?);
    let invitation = repo::invitations::get(tx, id)
        .await?
        .filter(Invitation::is_pending)
        .ok_or(ApiError::NotFound)?;
    ctx.require(OrgPermission::UsersManage)?;
    if invitation.org_role == OrgRole::Owner {
        ctx.require(OrgPermission::OwnersManage)?;
    }
    Ok(invitation)
}

/// Invite a person.
///
/// Sends an email with a link that is valid for 7 days. A pending invitation to the same address
/// is replaced. Needs `users.manage`, and `owners.manage` to invite an owner or to replace an
/// owner's invitation. Every business unit
/// is looked up in the caller's organization first: a unit of another organization is `404`.
#[utoipa::path(
    post,
    path = "/v1/invitations",
    tag = "team",
    operation_id = "createInvitation",
    request_body = CreateInvitation,
    responses(
        (status = 201, description = "The invitation; its email was sent.", body = InvitationBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` to invite an owner or to replace an owner's pending invitation; Enterprise Feature: `client_reviewer` in the Community Edition; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: a business unit of a membership is not in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a user of this organization already has this email address.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `email.invalid`, `memberships.not_member`, `memberships.duplicate_unit`, `memberships.archived_unit`, `memberships.client_reviewer_not_external`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 502, description = "Upstream Failed: the email service failed. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: email sending is not configured. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_invitation(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(request): ApiJson<CreateInvitation>,
) -> Result<(StatusCode, Json<InvitationBody>), ApiError> {
    // Team operations stay closed to API keys until S8a3 (S8a2 rule 2): `403`, nothing
    // changes, before any lookup or lock.
    ctx.require_user_session()?;
    let mut tx = ctx.tenant_tx().await?;
    let memberships = resolve_memberships(&mut tx, &request.memberships).await?;
    let role = org_role(request.org_role);
    ctx.require(OrgPermission::UsersManage)?;
    if role == OrgRole::Owner {
        ctx.require(OrgPermission::OwnersManage)?;
    }
    memberships.check_edition(state.extensions.edition)?;
    let mut errors = Vec::new();
    let email = validate::email(&request.email)
        .map_err(|reason| {
            errors.push(invalid_field(
                "/email",
                "email",
                reason,
                "The email address",
            ));
        })
        .ok();
    let memberships = memberships
        .validate(role, state.extensions.edition, "/memberships")
        .map_err(|issues| errors.extend(issues))
        .ok();
    let (Some(email), Some(memberships)) = (email, memberships) else {
        return Err(ApiError::Validation(errors));
    };
    mail_setup(&state)?;

    repo::organizations::lock(&mut tx).await?;
    // The new invitation replaces a pending one to the same address, which is a revocation:
    // replacing an owner invitation needs `owners.manage`, whatever the new role.
    let replaces_owner = repo::invitations::list_pending(&mut tx)
        .await?
        .iter()
        .any(|pending| pending.email == email && pending.org_role == OrgRole::Owner);
    if replaces_owner {
        ctx.require(OrgPermission::OwnersManage)?;
    }
    if repo::users::email_taken(&mut tx, &email).await? {
        return Err(ApiError::Conflict {
            detail: EMAIL_IN_USE,
        });
    }
    let now = state.clock.now();
    let token = LinkToken::generate();
    let invitation = repo::invitations::create(
        &mut tx,
        &NewInvitation {
            id: InvitationId::new(),
            email: &email,
            org_role: role,
            memberships: &memberships,
            invited_by: caller_id(&ctx),
            token_hash: token.hash(),
            now,
            expires_at: invitations::expiry(now),
        },
    )
    .await?;
    send_invitation(&state, &ctx, &mut tx, &invitation, &token).await?;
    tx.commit().await?;
    tracing::info!(
        event = "team.invitation.sent",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = %caller_id(&ctx),
        invitation_id = %invitation.id,
        org_role = role.as_str(),
        trace_id = trace_id(&request_id),
        "security event"
    );
    Ok((StatusCode::CREATED, Json(body(invitation, now))))
}

/// List pending invitations.
///
/// Invitations that are neither accepted nor revoked, newest first, including expired ones.
/// Needs `users.manage`.
#[utoipa::path(
    get,
    path = "/v1/invitations",
    tag = "team",
    operation_id = "listInvitations",
    responses(
        (status = 200, description = "The pending invitations.", body = InvitationList),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_invitations(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<InvitationList>, ApiError> {
    ctx.require_user_session()?;
    ctx.require(OrgPermission::UsersManage)?;
    let mut tx = ctx.tenant_tx().await?;
    let invitations = repo::invitations::list_pending(&mut tx).await?;
    tx.commit().await?;
    let now = state.clock.now();
    Ok(Json(InvitationList {
        invitations: invitations.into_iter().map(|i| body(i, now)).collect(),
    }))
}

/// Resend an invitation.
///
/// Sends a new link, valid for 7 days from now; the previous link stops working. Needs
/// `users.manage`, and `owners.manage` for an owner invitation.
#[utoipa::path(
    post,
    path = "/v1/invitations/{invitation_id}/resend",
    tag = "team",
    operation_id = "resendInvitation",
    params(("invitation_id" = String, Path, format = "uuid", description = "The invitation's ID.")),
    responses(
        (status = 200, description = "The invitation with its new expiry; the email was sent.", body = InvitationBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner invitation; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no pending invitation with this ID in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 502, description = "Upstream Failed: the email service failed. The previous link still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: email sending is not configured. The previous link still works.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn resend_invitation(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<Json<InvitationBody>, ApiError> {
    ctx.require_user_session()?;
    let mut tx = ctx.tenant_tx().await?;
    let current = managed_invitation(&ctx, &mut tx, &raw_id).await?;
    mail_setup(&state)?;
    let now = state.clock.now();
    let token = LinkToken::generate();
    let invitation = repo::invitations::resend(
        &mut tx,
        current.id,
        token.hash(),
        now,
        invitations::expiry(now),
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    send_invitation(&state, &ctx, &mut tx, &invitation, &token).await?;
    tx.commit().await?;
    tracing::info!(
        event = "team.invitation.resent",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = %caller_id(&ctx),
        invitation_id = %invitation.id,
        trace_id = trace_id(&request_id),
        "security event"
    );
    Ok(Json(body(invitation, now)))
}

/// Revoke an invitation.
///
/// Its link stops working at once. Needs `users.manage`, and `owners.manage` for an owner
/// invitation.
#[utoipa::path(
    delete,
    path = "/v1/invitations/{invitation_id}",
    tag = "team",
    operation_id = "revokeInvitation",
    params(("invitation_id" = String, Path, format = "uuid", description = "The invitation's ID.")),
    responses(
        (status = 204, description = "Revoked."),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner invitation; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no pending invitation with this ID in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn revoke_invitation(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    ctx.require_user_session()?;
    let mut tx = ctx.tenant_tx().await?;
    let invitation = managed_invitation(&ctx, &mut tx, &raw_id).await?;
    if !repo::invitations::revoke(&mut tx, invitation.id, state.clock.now()).await? {
        return Err(ApiError::NotFound);
    }
    tx.commit().await?;
    tracing::info!(
        event = "team.invitation.revoked",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = %caller_id(&ctx),
        invitation_id = %invitation.id,
        trace_id = trace_id(&request_id),
        "security event"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Look up an invitation.
///
/// What an invitation link is for, before the person accepts it. The token travels in the body,
/// never in a query string. Changes nothing. The request must carry `Origin` equal to the public
/// origin.
#[utoipa::path(
    post,
    path = "/v1/invitations/lookup",
    tag = "team",
    operation_id = "lookUpInvitation",
    request_body = InvitationLookup,
    responses(
        (status = 200, description = "The organization and the invited address.", body = InvitationPreviewBody),
        (status = 400, description = "Invalid Token: the link is unknown, expired, accepted, revoked, or replaced by a newer one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn look_up_invitation(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<InvitationLookup>,
) -> Result<Response, ApiError> {
    let token = LinkToken::parse(&request.token).ok_or(ApiError::InvalidToken)?;
    let preview = invitations::lookup(&state.pool, &token, state.clock.now())
        .await?
        .ok_or(ApiError::InvalidToken)?;
    let mut response = Json(InvitationPreviewBody {
        organization_name: preview.organization_name,
        organization_slug: preview.organization_slug,
        email: preview.email,
    })
    .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Accept an invitation.
///
/// Creates the account with the invitation's role and memberships and signs it in: the response
/// sets the `__Host-talvoro_session` cookie. Business units archived since the invitation was
/// sent are left out. The request must carry `Origin` equal to the public origin.
#[utoipa::path(
    post,
    path = "/v1/invitations/accept",
    tag = "team",
    operation_id = "acceptInvitation",
    request_body = AcceptInvitation,
    responses(
        (
            status = 200,
            description = "The new account, signed in. The session cookie is set.",
            body = crate::routes::auth::Me,
            headers(("Set-Cookie" = String, description = "The `__Host-talvoro_session` cookie.")),
        ),
        (status = 400, description = "Invalid Token: the link is unknown, expired, accepted, revoked, or replaced by a newer one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, so it signs nothing in. Nothing changes and the invitation still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin. Nothing changes and the invitation still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a user of this organization has had this email address since the invitation was sent.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `display_name.invalid_length`, `display_name.control_characters`, `password.too_short`, `password.too_long`, `password.equals_email`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn accept_invitation(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    _: NoBearer,
    ApiJson(request): ApiJson<AcceptInvitation>,
) -> Result<Response, ApiError> {
    let trace_id = trace_id(&request_id);
    let token = LinkToken::parse(&request.token).ok_or(ApiError::InvalidToken)?;
    let accepted = invitations::accept(
        &state.pool,
        state.passwords.clone(),
        &state.auth.sessions,
        state.extensions.edition,
        Acceptance {
            token,
            display_name: request.display_name,
            password: Secret::new(request.password),
        },
        state.clock.now(),
    )
    .await
    .map_err(|err| match err {
        AcceptError::InvalidToken => ApiError::InvalidToken,
        AcceptError::Invalid(issues) => ApiError::Validation(
            issues
                .into_iter()
                .map(|(field, reason)| match field {
                    AcceptField::DisplayName => {
                        invalid_field("/display_name", "display_name", reason, "The name")
                    }
                    AcceptField::Password => {
                        invalid_field("/password", "password", reason, "The password")
                    }
                })
                .collect::<Vec<FieldError>>(),
        ),
        AcceptError::EmailTaken { organization_id } => {
            tracing::info!(
                event = "team.invitation.accepted",
                outcome = "conflict",
                organization_id = %organization_id,
                trace_id,
                "security event"
            );
            ApiError::Conflict {
                detail: EMAIL_TAKEN_SINCE,
            }
        }
        AcceptError::Hashing => ApiError::internal(AcceptError::Hashing),
        AcceptError::Database(err) => err.into(),
    })?;
    let principal = accepted.principal;
    tracing::info!(
        event = "team.invitation.accepted",
        outcome = "success",
        organization_id = %principal.organization_id(),
        user_id = %principal.user_id,
        invitation_id = %accepted.invitation_id,
        session_id = %principal.session_id,
        trace_id,
        "security event"
    );
    let ctx = AuthContext::for_session(principal, state.pool.clone()).await?;
    let me = load_me(&ctx, state.extensions.edition).await?;
    let mut response = Json(me).into_response();
    let headers = response.headers_mut();
    headers.insert(SET_COOKIE, session_cookie(&accepted.token));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}
