//! Invitations (spec §7.5): send, list, resend, and revoke them, and the two public routes a
//! person uses to look one up and accept it.
//!
//! An invitation link is `{PUBLIC_ORIGIN}/auth/accept-invitation#token=…`. Only the SHA-256 of
//! its token is stored, and the public routes take the token in the request body, never in a
//! query string (ADR 0003 §3).
//!
//! Creating, replacing, and resending an invitation run in three steps (ADR 0007 §2): a first
//! guarded transaction takes the organization lock, re-reads the caller's credential, runs every
//! guard, and stores nothing; the email is then sent with no transaction and no lock; a second
//! guarded transaction takes the lock again, re-reads the caller, compares the state the guards
//! saw, and writes. A failed send therefore changes nothing, and a slow provider holds up no
//! other team write.
//!
//! The send and the second transaction run in a task of their own ([`finish_issuance`]): a
//! client that disconnects during the send does not stop them.
//!
//! Security events (spec §4) are logged at `info` with IDs only: never an email or a token.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::invitations::{self, ACCEPT_PATH, AcceptError, AcceptField, Acceptance};
use ats_core::auth::link_token::LinkToken;
use ats_core::auth::permissions::{BusinessUnitRole, OrgPermission};
use ats_core::auth::team::{self, Standing};
use ats_core::auth::validate;
use ats_core::country_packs::NoticeLocale;
use ats_core::email::{EmailError, EmailSender, OutboundEmail};
use ats_core::extensions::license::EnterpriseModule;
use ats_core::ids::{BusinessUnitId, InvitationId};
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
use tokio::sync::oneshot;
use tracing::Instrument;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, DeferredSession, NoBearer, session_cookie};
use crate::emails;
use crate::error::{ApiError, ApiJson, FieldError, HandlerPanicked, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::{OrgRoleName, load_me, trace_id};
use crate::routes::countries::NoticeLocaleName;
use crate::routes::roles::{org_role, org_role_name};
use crate::routes::team::{
    MembershipBody, OVERLAP, actor_fields, caller_error, check_membership_list,
    credential_accepted, database_error, end_guarded, invalid_field, membership_bodies, path_id,
    resolve_memberships,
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
    #[schema(max_items = 100)]
    pub memberships: Vec<MembershipBody>,
    /// The language of the invitation email: the one of the interface that sends the request.
    /// Default `en-US`.
    #[serde(default)]
    #[schema(value_type = Option<NoticeLocaleName>)]
    pub locale: Option<NoticeLocale>,
}

impl std::fmt::Debug for CreateInvitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CreateInvitation([REDACTED])")
    }
}

/// How to resend an invitation. The whole body is optional.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResendInvitation {
    /// The language of the invitation email: the one of the interface that sends the request.
    /// Default `en-US`, whatever the language of the earlier emails.
    #[serde(default)]
    #[schema(value_type = Option<NoticeLocaleName>)]
    pub locale: Option<NoticeLocale>,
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

/// Sends `email` with no transaction open and no lock held, under one end-to-end deadline.
async fn send(
    sender: &dyn EmailSender,
    deadline: Duration,
    email: OutboundEmail,
) -> Result<(), ApiError> {
    match tokio::time::timeout(deadline, sender.send(email)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(emails::send_error(error)),
        Err(_) => Err(emails::send_error(EmailError::Unavailable)),
    }
}

/// What the caller may do with an invitation of this role, on the rows read under the lock (spec
/// §6.2, P16): `users.manage`, `owners.manage` for an owner invitation, and an API key acts on
/// `member` invitations only. The role is the requested one for a creation, the stored one of a
/// pending invitation for a replacement, a resend, and a revocation.
fn permit(standing: &Standing, role: OrgRole) -> Result<(), ApiError> {
    if !standing.has(OrgPermission::UsersManage) {
        return Err(ApiError::Forbidden);
    }
    if role == OrgRole::Owner && !standing.has(OrgPermission::OwnersManage) {
        return Err(ApiError::Forbidden);
    }
    if standing.is_api_key() && role != OrgRole::Member {
        return Err(ApiError::Forbidden);
    }
    Ok(())
}

/// The state a guard saw (ADR 0007 §2): the newest invitation row of the address in any status,
/// and, when it is pending, its ID and token hash (the invitation's version).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Observed {
    newest: Option<InvitationId>,
    pending: Option<(InvitationId, [u8; 32])>,
}

impl Observed {
    fn of(newest: Option<&Invitation>) -> Self {
        Self {
            newest: newest.map(|invitation| invitation.id),
            pending: newest
                .filter(|invitation| invitation.is_pending())
                .map(|invitation| (invitation.id, invitation.token_hash)),
        }
    }
}

/// `now` truncated to the microsecond the repository stores, raised to one microsecond after
/// `after` when there is one: a row's time is strictly later than every earlier row of its
/// address, whatever the clock does (spec §7.5).
fn later_than(now: Timestamp, after: Option<Timestamp>) -> Timestamp {
    let mut micros = now.as_microsecond();
    if let Some(after) = after {
        micros = micros.max(after.as_microsecond().saturating_add(1));
    }
    Timestamp::from_microsecond(micros).unwrap_or(now)
}

/// The caller's display name for an email that names its sender: a user session's. An API key's
/// email names the organization and no person (spec §7.5).
async fn inviter_name(tx: &mut TenantTx, standing: &Standing) -> Result<Option<String>, ApiError> {
    if standing.is_api_key() {
        return Ok(None);
    }
    let user = repo::users::get(tx, standing.responsible_user)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    Ok(Some(user.display_name))
}

/// What the first guarded transaction of an issuance decides, and the second one writes.
struct Prepared {
    observed: Observed,
    id: InvitationId,
    email: String,
    sent_at: Timestamp,
    expires_at: Timestamp,
    organization_name: String,
    inviter_name: Option<String>,
    locale: NoticeLocale,
}

async fn guarded(state: &AppState, ctx: &AuthContext) -> Result<(TenantTx, Standing), ApiError> {
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    repo::organizations::lock(&mut tx)
        .await
        .map_err(|error| database_error(error, state.lock_timeout))?;
    let standing = team::recheck(&mut tx, &ctx.caller()?, state.clock.as_ref())
        .await
        .map_err(|error| caller_error(error, state.lock_timeout))?;
    Ok((tx, standing))
}

/// Whether the caller's organization may grant `client_reviewer`.
fn white_label(ctx: &AuthContext) -> bool {
    ctx.enterprise_module(EnterpriseModule::WhiteLabelRpo)
}

/// Every guard of a creation or a replacement. In the first transaction (`observed` is `None`)
/// the units come before the permissions, as everywhere (`routes/team.rs`); in the second, the
/// checks that depend only on the caller come first, then the comparison with the observed state,
/// so a caller who lost a permission never learns that someone else changed the address
/// (ADR 0007 §2 step 3).
async fn create_guards(
    tx: &mut TenantTx,
    standing: &Standing,
    request: &CreateInvitation,
    observed: Option<Observed>,
    white_label_rpo: bool,
) -> Result<
    (
        String,
        BTreeMap<BusinessUnitId, BusinessUnitRole>,
        Option<Invitation>,
    ),
    ApiError,
> {
    let role = org_role(request.org_role);
    let resolved = if observed.is_none() {
        let resolved = resolve_memberships(tx, &request.memberships).await?;
        permit(standing, role)?;
        Some(resolved)
    } else {
        permit(standing, role)?;
        None
    };
    // The address is normalized before it is looked up. An invalid one is a `422` below, so a
    // lookup of the raw text would only find nothing.
    let email = validate::email(&request.email);
    let newest = match &email {
        Ok(email) => repo::invitations::newest_for_address(tx, email).await?,
        Err(_) => None,
    };
    if let Some(observed) = observed
        && observed != Observed::of(newest.as_ref())
    {
        return Err(ApiError::Conflict { detail: OVERLAP });
    }
    // The invitation this one replaces is revoked by the request, so replacing a privileged one
    // needs what managing it needs, and an API key never replaces one (P16). This runs before
    // the validation below: a key gets `403` there, whatever else is wrong with its request.
    if let Some(pending) = newest.as_ref().filter(|invitation| invitation.is_pending()) {
        permit(standing, pending.org_role)?;
    }
    let resolved = match resolved {
        Some(resolved) => resolved,
        None => resolve_memberships(tx, &request.memberships).await?,
    };
    resolved.check_license(white_label_rpo, &BTreeMap::new())?;
    let mut errors = Vec::new();
    let email = email
        .map_err(|reason| {
            errors.push(invalid_field(
                "/email",
                "email",
                reason,
                "The email address",
            ));
        })
        .ok();
    let memberships = resolved
        .validate(role, "/memberships")
        .map_err(|issues| errors.extend(issues))
        .ok();
    let (Some(email), Some(memberships)) = (email, memberships) else {
        return Err(ApiError::Validation(errors));
    };
    if repo::users::email_taken(tx, &email).await? {
        return Err(ApiError::Conflict {
            detail: EMAIL_IN_USE,
        });
    }
    Ok((email, memberships, newest))
}

/// Runs steps 2 and 3 of an issuance, and records the credential as accepted, in a tracked task
/// that a dropped request does not cancel: once the provider may have the email, the link in it
/// must be stored (ADR 0007 §2). The request waits for the task and answers with its result. A
/// graceful shutdown waits for it too. A refusal of step 1 has no steps left, so it is recorded
/// and returned here.
async fn finish_issuance<T, F>(
    state: AppState,
    caller: DeferredSession,
    begun: Result<F, ApiError>,
) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    let steps = match begun {
        Ok(steps) => steps,
        Err(error) => {
            let result = Err(error);
            if credential_accepted(&result) {
                caller.record_accepted(&state).await;
            }
            return result;
        }
    };
    let (answer, answered) = oneshot::channel();
    let background = state.background.clone();
    background.spawn(
        async move {
            let result = steps.await;
            // Recorded only after the final credential check passed: a `401` there records
            // nothing.
            if credential_accepted(&result) {
                caller.record_accepted(&state).await;
            }
            // Nobody is left to answer when the request was dropped.
            let _ = answer.send(result);
        }
        .in_current_span(),
    );
    // The task ends without an answer only if it panicked.
    answered
        .await
        .unwrap_or_else(|_| Err(ApiError::internal(HandlerPanicked)))
}

/// Step 1 of a creation or a replacement. Returns steps 2 and 3, for [`finish_issuance`].
async fn create(
    state: AppState,
    ctx: AuthContext,
    request: CreateInvitation,
    trace_id: String,
) -> Result<
    impl Future<Output = Result<(StatusCode, Json<InvitationBody>), ApiError>> + Send + use<>,
    ApiError,
> {
    let role = org_role(request.org_role);
    // Filters before any lock (ADR 0007 §1): the permission, the role a key may invite, and the
    // size and shape of the membership list (§2 step 1). The checks under the lock decide.
    ctx.require(OrgPermission::UsersManage)?;
    if role == OrgRole::Owner {
        ctx.require(OrgPermission::OwnersManage)?;
    }
    if ctx.is_api_key() && role != OrgRole::Member {
        return Err(ApiError::Forbidden);
    }
    check_membership_list(&request.memberships, "/memberships")?;

    // Step 1: guard, store nothing.
    let prepared = {
        let (mut tx, standing) = guarded(&state, &ctx).await?;
        let outcome = async {
            let (email, _memberships, newest) =
                create_guards(&mut tx, &standing, &request, None, white_label(&ctx)).await?;
            mail_setup(&state)?;
            let organization = repo::organizations::current(&mut tx)
                .await?
                .ok_or(ApiError::Unauthenticated)?;
            let inviter_name = inviter_name(&mut tx, &standing).await?;
            let sent_at = later_than(standing.now, newest.as_ref().map(|n| n.created_at));
            let prepared = Prepared {
                observed: Observed::of(newest.as_ref()),
                id: InvitationId::new(),
                email,
                sent_at,
                expires_at: invitations::expiry(sent_at),
                organization_name: organization.name,
                inviter_name,
                locale: request.locale.unwrap_or(NoticeLocale::EnUs),
            };
            Ok::<_, ApiError>(prepared)
        }
        .await;
        end_guarded(tx, outcome, state.lock_timeout).await?
    };

    Ok(async move {
        // Step 2: send, with nothing stored and no lock.
        let token = LinkToken::generate();
        deliver(&state, &prepared, &token).await?;

        // Step 3: write, after the caller and every guard are checked again.
        let (mut tx, standing) = guarded(&state, &ctx).await?;
        let outcome = async {
            let (email, memberships, newest) = create_guards(
                &mut tx,
                &standing,
                &request,
                Some(prepared.observed),
                white_label(&ctx),
            )
            .await?;
            let replaced = match newest.as_ref().filter(|invitation| invitation.is_pending()) {
                Some(pending) => {
                    if !repo::invitations::revoke_observed(
                        &mut tx,
                        pending.id,
                        pending.token_hash,
                        standing.now,
                    )
                    .await?
                    {
                        return Err(ApiError::Conflict { detail: OVERLAP });
                    }
                    Some(pending.id)
                }
                None => None,
            };
            let invitation = repo::invitations::insert(
                &mut tx,
                &NewInvitation {
                    id: prepared.id,
                    email: &email,
                    org_role: role,
                    memberships: &memberships,
                    invited_by: standing.responsible_user,
                    token_hash: token.hash(),
                    now: prepared.sent_at,
                    expires_at: prepared.expires_at,
                },
            )
            .await?;
            Ok::<_, ApiError>((invitation, replaced))
        }
        .await;
        let (invitation, replaced) = end_guarded(tx, outcome, state.lock_timeout).await?;
        let actor = actor_fields(standing.actor);
        tracing::info!(
            event = "team.invitation.sent",
            outcome = "success",
            organization_id = %ctx.organization_id,
            user_id = actor.user_id,
            api_key_id = actor.api_key_id,
            invitation_id = %invitation.id,
            replaced_invitation_id = replaced.map(tracing::field::display),
            org_role = role.as_str(),
            trace_id = %trace_id,
            "security event"
        );
        Ok((
            StatusCode::CREATED,
            Json(body(invitation, state.clock.now())),
        ))
    })
}

/// Step 2 of an issuance: builds the email of `prepared` with `token` and sends it. Each call is
/// its own issuance, with its own idempotency key.
async fn deliver(state: &AppState, prepared: &Prepared, token: &LinkToken) -> Result<(), ApiError> {
    let (sender, origin) = mail_setup(state)?;
    let link = token.link(origin, ACCEPT_PATH);
    let email = emails::invitation(&emails::Invitation {
        id: prepared.id,
        to: &prepared.email,
        organization_name: &prepared.organization_name,
        inviter_name: prepared.inviter_name.as_deref(),
        link: &link,
        sent_at: prepared.sent_at,
        expires_at: prepared.expires_at,
        issuance_id: Uuid::new_v4(),
        locale: prepared.locale,
    })
    .map_err(emails::send_error)?;
    send(sender, state.email_send_deadline, email).await
}

/// The caller's own invitation by ID, pending, in the caller's organization (`404` otherwise).
async fn pending_invitation(tx: &mut TenantTx, raw_id: &str) -> Result<Invitation, ApiError> {
    let id = InvitationId::from_uuid(path_id(raw_id)?);
    repo::invitations::get(tx, id)
        .await?
        .filter(Invitation::is_pending)
        .ok_or(ApiError::NotFound)
}

/// Step 1 of a resend. Returns steps 2 and 3, for [`finish_issuance`].
async fn resend(
    state: AppState,
    ctx: AuthContext,
    raw_id: String,
    locale: NoticeLocale,
    trace_id: String,
) -> Result<impl Future<Output = Result<Json<InvitationBody>, ApiError>> + Send + use<>, ApiError> {
    path_id(&raw_id)?;
    ctx.require(OrgPermission::UsersManage)?;

    // Step 1: guard, store nothing.
    let (target, prepared) = {
        let (mut tx, standing) = guarded(&state, &ctx).await?;
        let outcome = async {
            let target = pending_invitation(&mut tx, &raw_id).await?;
            permit(&standing, target.org_role)?;
            mail_setup(&state)?;
            let newest = repo::invitations::newest_for_address(&mut tx, &target.email).await?;
            let organization = repo::organizations::current(&mut tx)
                .await?
                .ok_or(ApiError::Unauthenticated)?;
            let inviter_name = inviter_name(&mut tx, &standing).await?;
            let sent_at = later_than(standing.now, Some(target.sent_at));
            let prepared = Prepared {
                observed: Observed::of(newest.as_ref()),
                id: target.id,
                email: target.email.clone(),
                sent_at,
                expires_at: invitations::expiry(sent_at),
                organization_name: organization.name,
                inviter_name,
                locale,
            };
            Ok::<_, ApiError>((target, prepared))
        }
        .await;
        end_guarded(tx, outcome, state.lock_timeout).await?
    };

    Ok(async move {
        // Step 2: send.
        let token = LinkToken::generate();
        deliver(&state, &prepared, &token).await?;

        // Step 3: write. The caller's permissions come first, on the role the invitation has (it
        // never changes); then the comparison; the statement carries the observed token hash.
        let (mut tx, standing) = guarded(&state, &ctx).await?;
        let outcome = async {
            permit(&standing, target.org_role)?;
            let newest = repo::invitations::newest_for_address(&mut tx, &target.email).await?;
            if Observed::of(newest.as_ref()) != prepared.observed {
                return Err(ApiError::Conflict { detail: OVERLAP });
            }
            let (_, observed_hash) = prepared.observed.pending.ok_or(ApiError::NotFound)?;
            let invitation = repo::invitations::resend_observed(
                &mut tx,
                target.id,
                observed_hash,
                token.hash(),
                prepared.sent_at,
                prepared.expires_at,
            )
            .await?
            .ok_or(ApiError::Conflict { detail: OVERLAP })?;
            Ok::<_, ApiError>(invitation)
        }
        .await;
        let invitation = end_guarded(tx, outcome, state.lock_timeout).await?;
        let actor = actor_fields(standing.actor);
        tracing::info!(
            event = "team.invitation.resent",
            outcome = "success",
            organization_id = %ctx.organization_id,
            user_id = actor.user_id,
            api_key_id = actor.api_key_id,
            invitation_id = %invitation.id,
            trace_id = %trace_id,
            "security event"
        );
        Ok(Json(body(invitation, state.clock.now())))
    })
}

async fn revoke(
    state: &AppState,
    ctx: &AuthContext,
    raw_id: &str,
    trace_id: &str,
) -> Result<StatusCode, ApiError> {
    path_id(raw_id)?;
    ctx.require(OrgPermission::UsersManage)?;
    // One guarded transaction: the lock, the caller, the target, and the revocation. It stays
    // bound to the ID in the path and never follows the address (ADR 0007 §2).
    let (mut tx, standing) = guarded(state, ctx).await?;
    let outcome = async {
        let invitation = pending_invitation(&mut tx, raw_id).await?;
        permit(&standing, invitation.org_role)?;
        if !repo::invitations::revoke(&mut tx, invitation.id, standing.now).await? {
            return Err(ApiError::NotFound);
        }
        Ok::<_, ApiError>(invitation)
    }
    .await;
    let invitation = end_guarded(tx, outcome, state.lock_timeout).await?;
    let actor = actor_fields(standing.actor);
    tracing::info!(
        event = "team.invitation.revoked",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = actor.user_id,
        api_key_id = actor.api_key_id,
        invitation_id = %invitation.id,
        trace_id,
        "security event"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Invite a person.
///
/// Sends an email with a link that is valid for 7 days. A pending invitation to the same address
/// is replaced once the email is sent: nothing is stored before it, so a failed send leaves
/// every invitation as it was. Needs `users.manage`, and `owners.manage` to invite an owner or to
/// replace an owner's invitation. Every business unit is looked up in the caller's organization
/// first: a unit of another organization is `404`. At most 100 business unit roles, one per unit.
///
/// Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
#[utoipa::path(
    post,
    path = "/v1/invitations",
    tag = "team",
    operation_id = "createInvitation",
    request_body = CreateInvitation,
    responses(
        (status = 201, description = "The invitation; its email was sent.", body = InvitationBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` to invite an owner or to replace an owner's pending invitation; an API key invites a `member` only and never replaces a pending `owner` or `admin` invitation; Enterprise Feature: `client_reviewer` in the Community Edition; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: a business unit of a membership is not in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a user of this organization already has this email address, or an overlapping request for the same address committed first. Repeat the operation.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `email.invalid`, `memberships.too_many`, `memberships.not_member`, `memberships.duplicate_unit`, `memberships.archived_unit`, `memberships.client_reviewer_not_external`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 502, description = "Upstream Failed: the email service failed. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: email sending is not configured, or a lock wait timed out (`Retry-After` says when to retry). Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_invitation(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    request: Result<ApiJson<CreateInvitation>, ApiError>,
) -> Result<(StatusCode, Json<InvitationBody>), ApiError> {
    let begun = async {
        let ApiJson(request) = request?;
        let trace_id = trace_id(&request_id).to_owned();
        create(state.clone(), caller.0.clone(), request, trace_id).await
    }
    .await;
    finish_issuance(state, caller, begun).await
}

/// List pending invitations.
///
/// Invitations that are neither accepted nor revoked, newest first, including expired ones.
/// Needs `users.manage`, which an organization-wide `admin` API key holds.
#[utoipa::path(
    get,
    path = "/v1/invitations",
    tag = "team",
    operation_id = "listInvitations",
    responses(
        (status = 200, description = "The pending invitations.", body = InvitationList),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_invitations(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<InvitationList>, ApiError> {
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
/// Sends a new link, valid for 7 days from now; the previous link stops working once the new one
/// is stored, and keeps working if the send fails. Needs `users.manage`, and `owners.manage` for
/// an owner invitation.
///
/// Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
#[utoipa::path(
    post,
    path = "/v1/invitations/{invitation_id}/resend",
    tag = "team",
    operation_id = "resendInvitation",
    params(("invitation_id" = String, Path, format = "uuid", description = "The invitation's ID.")),
    request_body(
        content = ref("#/components/schemas/ResendInvitation"),
        content_type = "application/json",
        description = "Optional. Omit the body to send the email in `en-US`."
    ),
    responses(
        (status = 200, description = "The invitation with its new expiry; the email was sent.", body = InvitationBody),
        (status = 400, description = "Malformed Request: the body is not valid JSON.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner invitation; an API key on a pending `owner` or `admin` invitation; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no pending invitation with this ID in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: an overlapping request for the same invitation committed first, or a revocation committed during the send. Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, description = "Unsupported Media Type: a nonempty body must be JSON.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: the body has an unknown field, or `locale` is not `en-US` or `pt-BR`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 502, description = "Upstream Failed: the email service failed. The previous link still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: email sending is not configured, or a lock wait timed out (`Retry-After` says when to retry). The previous link still works.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn resend_invitation(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(raw_id): Path<String>,
    request: Result<Option<ApiJson<ResendInvitation>>, ApiError>,
) -> Result<Json<InvitationBody>, ApiError> {
    let begun = async {
        let locale = request?
            .and_then(|ApiJson(request)| request.locale)
            .unwrap_or(NoticeLocale::EnUs);
        let trace_id = trace_id(&request_id).to_owned();
        resend(state.clone(), caller.0.clone(), raw_id, locale, trace_id).await
    }
    .await;
    finish_issuance(state, caller, begun).await
}

/// Revoke an invitation.
///
/// Its link stops working at once. Needs `users.manage`, and `owners.manage` for an owner
/// invitation.
///
/// Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
#[utoipa::path(
    delete,
    path = "/v1/invitations/{invitation_id}",
    tag = "team",
    operation_id = "revokeInvitation",
    params(("invitation_id" = String, Path, format = "uuid", description = "The invitation's ID.")),
    responses(
        (status = 204, description = "Revoked."),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner invitation; an API key on a pending `owner` or `admin` invitation; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no pending invitation with this ID in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn revoke_invitation(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let result = revoke(&state, &caller.0, &raw_id, trace_id(&request_id)).await;
    if credential_accepted(&result) {
        caller.record_accepted(&state).await;
    }
    result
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
/// sets the `__Host-veytor_session` cookie. Business units archived since the invitation was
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
            headers(("Set-Cookie" = String, description = "The `__Host-veytor_session` cookie. Also clears `__Host-talvoro_session` of 1.0.0.")),
        ),
        (status = 400, description = "Invalid Token: the link is unknown, expired, accepted, revoked, or replaced by a newer one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header, so it signs nothing in. Nothing changes and the invitation still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The invitation requires an Enterprise feature, or `Origin` is missing or not the public origin. Nothing changes and the invitation still works.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a user of this organization has had this email address since the invitation was sent.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `display_name.invalid_length`, `display_name.control_characters`, `password.too_short`, `password.too_long`, `password.equals_email`, `memberships.archived_unit` (no grant remains for a reviewer); or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed and the invitation still works.", body = ProblemDetails, content_type = "application/problem+json"),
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
        state.extensions.license.as_ref(),
        Acceptance {
            token,
            display_name: request.display_name,
            password: Secret::new(request.password),
        },
        state.clock.as_ref(),
        state.lock_timeout,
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
        AcceptError::EnterpriseFeature => ApiError::EnterpriseFeature,
        AcceptError::ReviewerGrantLost => ApiError::Validation(vec![FieldError::with_code(
            "/memberships",
            "memberships.archived_unit",
            "A reviewer membership of this invitation can no longer be granted; ask for a new invitation.",
        )]),
        AcceptError::Hashing => ApiError::internal(AcceptError::Hashing),
        AcceptError::Database(err) => database_error(err, state.lock_timeout),
    })?;
    let principal = accepted.principal;
    tracing::info!(
        event = "team.invitation.accepted",
        outcome = "success",
        organization_id = %principal.organization_id(),
        user_id = %principal.user_id(),
        invitation_id = %accepted.invitation_id,
        session_id = %principal.session_id(),
        trace_id,
        "security event"
    );
    // The status the grant was decided under: one instant for the commit and its `Me`.
    let ctx = AuthContext::for_session(
        principal,
        accepted.staff_principal,
        state.pool.clone(),
        accepted.license,
    )
    .await?;
    let me = load_me(&ctx).await?;
    let mut response = Json(me).into_response();
    let headers = response.headers_mut();
    for cookie in session_cookie(&accepted.token) {
        headers.append(SET_COOKIE, cookie);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// A new row's time is strictly later than every earlier row of its address and never
        /// earlier than the clock, whatever the clock does (spec §7.5).
        #[test]
        fn a_new_rows_time_is_strictly_later_than_the_newest(
            now in 0i64..4_000_000_000_000_000,
            newest in proptest::option::of(0i64..4_000_000_000_000_000),
        ) {
            let now = Timestamp::from_microsecond(now).unwrap();
            let newest = newest.map(|at| Timestamp::from_microsecond(at).unwrap());
            let chosen = later_than(now, newest);
            prop_assert!(chosen.as_microsecond() >= now.as_microsecond());
            if let Some(newest) = newest {
                prop_assert!(chosen > newest);
            }
            // Whole microseconds: what the repository stores.
            prop_assert_eq!(chosen.subsec_nanosecond() % 1_000, 0);
        }
    }

    #[test]
    fn a_held_clock_still_moves_each_time_forward_by_a_microsecond() {
        let now: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        let first = later_than(now, None);
        let second = later_than(now, Some(first));
        let third = later_than(now, Some(second));
        assert_eq!(first, now);
        assert_eq!(second.as_microsecond(), first.as_microsecond() + 1);
        assert_eq!(third.as_microsecond(), first.as_microsecond() + 2);
    }
}
