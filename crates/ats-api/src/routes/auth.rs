//! Sign-in, sign-out, and the signed-in user (spec §7.3).
//!
//! Security events (spec §4) are logged at `info` with the event name, IDs, outcome, and
//! `trace_id`; never an email, a slug, a password, or a token.

use std::collections::{BTreeMap, BTreeSet};

use ats_core::auth::mcp_keys;
use ats_core::auth::permissions::OrgPermission;
use ats_core::auth::sign_in::{SignInAttempt, SignInError, SignInService};
use ats_core::extensions::Edition;
use ats_core::repo;
use ats_core::secret::Secret;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{
    AuthContext, ClientIp, NoBearer, cleared_session_cookies, optional_session, session_cookie,
};
use crate::error::{ApiError, ApiJson, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::business_units::distance_name;
use crate::routes::license::{ModuleName, module_names};
use crate::routes::roles::{edition_name, org_role_name, unit_role_name};

/// Sign-in credentials.
#[derive(Deserialize, ToSchema)]
pub struct SignInRequest {
    /// The organization's slug, as the user types it.
    pub organization_slug: String,
    /// Compared case-insensitively after trimming.
    pub email: String,
    /// Not trimmed.
    pub password: String,
}

impl std::fmt::Debug for SignInRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignInRequest([REDACTED])")
    }
}

/// The build's edition.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditionName {
    Community,
    Enterprise,
}

/// The edition shown before sign-in.
#[derive(Debug, Serialize, ToSchema)]
pub struct EditionInfo {
    pub edition: EditionName,
}

/// Report the edition of the install without requiring credentials: `enterprise` when the build
/// is Enterprise and at least one license is valid. It names no organization and no license.
#[utoipa::path(
    get,
    path = "/v1/edition",
    tag = "meta",
    operation_id = "getEdition",
    responses((status = 200, description = "The effective edition of the install.", body = EditionInfo)),
)]
pub async fn get_edition(State(state): State<AppState>) -> Json<EditionInfo> {
    let licensed = state.extensions.license.any_valid(state.clock.now());
    Json(EditionInfo {
        edition: edition_name(if licensed {
            state.extensions.edition
        } else {
            Edition::Community
        }),
    })
}

/// An organization role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrgRoleName {
    Owner,
    Admin,
    Member,
}

/// A business unit membership role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BusinessUnitRoleName {
    Recruiter,
    HiringManager,
    Interviewer,
    ClientReviewer,
}

/// A distance unit.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DistanceUnitName {
    Km,
    Mi,
}

/// The signed-in user.
// `Debug` never shows the email or the name (REL-08). These notes are plain comments so the
// OpenAPI description stays as it is.
#[derive(Serialize, ToSchema)]
pub struct MeUser {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    // Personal data: never log it.
    pub email: String,
    pub display_name: String,
    pub org_role: OrgRoleName,
}

impl std::fmt::Debug for MeUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeUser")
            .field("id", &self.id)
            .field("email", &"[REDACTED]")
            .field("display_name", &"[REDACTED]")
            .field("org_role", &self.org_role)
            .finish()
    }
}

/// The signed-in user's organization.
#[derive(Debug, Serialize, ToSchema)]
pub struct MeOrganization {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub slug: String,
    pub name: String,
}

/// A business unit the signed-in user can read.
#[derive(Debug, Serialize, ToSchema)]
pub struct MeBusinessUnit {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    /// ISO 3166-1 alpha-2.
    pub country_code: String,
    /// ISO 4217.
    pub currency_code: String,
    pub distance_unit: DistanceUnitName,
    pub is_external_client: bool,
    pub archived: bool,
    /// The membership role, or `null` for owners and admins.
    pub role: Option<BusinessUnitRoleName>,
}

/// The signed-in user's permissions.
#[derive(Debug, Serialize, ToSchema)]
pub struct MePermissions {
    /// Organization-wide permissions, such as `organization.read`.
    pub organization: Vec<String>,
    /// Permissions per business unit ID, such as `jobs.read`.
    pub business_units: BTreeMap<String, Vec<String>>,
}

/// The API key a request authenticated with.
#[derive(Debug, Serialize, ToSchema)]
pub struct MeApiKey {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    /// `tlv_<key_id>`: identifies the key and cannot authenticate.
    pub display_prefix: String,
    pub grant: crate::routes::api_keys::ApiKeyGrantBody,
}

/// The caller (the signed-in user, or the API key), their organization, the business units
/// they can read, and their permissions.
// `Debug` shows the user through `MeUser`'s, so never the email (REL-08).
#[derive(Debug, Serialize, ToSchema)]
pub struct Me {
    pub edition: EditionName,
    /// The Enterprise modules the organization's license allows now; empty in the Community
    /// Edition.
    pub enterprise_modules: Vec<ModuleName>,
    /// The signed-in user; `null` for a request authenticated by an API key (§7.3).
    pub user: Option<MeUser>,
    /// The API key of a request authenticated with one; absent for a signed-in user.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub api_key: Option<MeApiKey>,
    pub organization: MeOrganization,
    pub business_units: Vec<MeBusinessUnit>,
    pub permissions: MePermissions,
}

pub(crate) fn trace_id(request_id: &Option<Extension<RequestId>>) -> &str {
    request_id.as_ref().map_or("-", |Extension(id)| id.as_str())
}

/// Sign in.
///
/// Organization slug, email, and password. On success the response sets the
/// `__Host-veytor_session` cookie (`HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`, no `Domain`).
/// Every credential failure gets the same `401 invalid-credentials`. The request must carry
/// `Origin` equal to the public origin.
#[utoipa::path(
    post,
    path = "/v1/auth/sessions",
    tag = "auth",
    operation_id = "createSession",
    request_body = SignInRequest,
    responses(
        (
            status = 200,
            description = "Signed in. The session cookie is set.",
            body = Me,
            headers(("Set-Cookie" = String, description = "The `__Host-veytor_session` cookie. Also clears `__Host-talvoro_session` of 1.0.0.")),
        ),
        (status = 401, description = "Invalid Credentials: the organization, email, or password is incorrect, or the user is deactivated. One body for every cause. Or Unauthenticated: the request carries an `Authorization` header, so it sets no session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: a field is missing or has the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (
            status = 429,
            description = "Rate Limited: too many failed sign-ins for this organization and email, or from this address. The password was not checked.",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets.")),
        ),
    ),
)]
pub async fn create_session(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(client_ip): ClientIp,
    _: NoBearer,
    ApiJson(body): ApiJson<SignInRequest>,
) -> Result<Response, ApiError> {
    let trace_id = trace_id(&request_id);
    let service = SignInService::new(
        state.pool.clone(),
        state.passwords.clone(),
        state.auth.sessions,
    );
    let attempt = SignInAttempt {
        organization_slug: body.organization_slug,
        email: body.email,
        password: Secret::new(body.password),
        client_ip,
    };
    let signed_in = match service.sign_in(attempt, state.clock.now()).await {
        Ok(signed_in) => signed_in,
        Err(SignInError::RateLimited { limit, retry_after }) => {
            tracing::info!(
                event = "auth.sign_in.rate_limited",
                outcome = "rate_limited",
                limit = limit.as_str(),
                retry_after_secs = retry_after.as_secs(),
                trace_id,
                "security event"
            );
            return Err(ApiError::RateLimited { retry_after });
        }
        Err(SignInError::InvalidCredentials {
            organization_id,
            user_id,
        }) => {
            tracing::info!(
                event = "auth.sign_in.failed",
                outcome = "failure",
                organization_id = organization_id.map(|id| id.to_string()),
                user_id = user_id.map(|id| id.to_string()),
                trace_id,
                "security event"
            );
            return Err(ApiError::InvalidCredentials);
        }
        Err(SignInError::Hashing) => return Err(ApiError::internal(SignInError::Hashing)),
        Err(SignInError::Database(err)) => return Err(err.into()),
    };
    let principal = signed_in.principal;
    tracing::info!(
        event = "auth.sign_in.succeeded",
        outcome = "success",
        organization_id = %principal.organization_id(),
        user_id = %principal.user_id(),
        session_id = %principal.session_id(),
        password_rehashed = signed_in.rehashed,
        trace_id,
        "security event"
    );
    let ctx = {
        let license = state.license_status(principal.organization_id());
        AuthContext::for_session(
            principal,
            signed_in.staff_principal,
            state.pool.clone(),
            license,
        )
        .await?
    };
    let me = load_me(&ctx).await?;
    let mut response = (StatusCode::OK, axum::Json(me)).into_response();
    let headers = response.headers_mut();
    for cookie in session_cookie(&signed_in.token) {
        headers.append(SET_COOKIE, cookie);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Sign out.
///
/// Ends the current session and clears the cookie. Without a valid session it still returns
/// `204` and clears the cookie. The request must carry `Origin` equal to the public origin.
#[utoipa::path(
    delete,
    path = "/v1/auth/sessions/current",
    tag = "auth",
    operation_id = "deleteCurrentSession",
    responses(
        (
            status = 204,
            description = "Signed out, or there was no session. The cookie is cleared.",
            headers(("Set-Cookie" = String, description = "Clears the `__Host-veytor_session` cookie, and `__Host-talvoro_session` of 1.0.0.")),
        ),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header. A request with an API key never ends or clears a session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected: `Origin` is missing or not the public origin. The session is kept.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_current_session(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    _: NoBearer,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(ctx) = optional_session(&headers, &state).await?
        && let Some(session) = ctx.session().cloned()
    {
        let mut tx = ctx.tenant_tx().await?;
        repo::authorization::lock_user(&mut tx, session.user_id()).await?;
        repo::sessions::revoke(&mut tx, session.session_id(), state.clock.now()).await?;
        tx.commit().await?;
        tracing::info!(
            event = "auth.sign_out",
            outcome = "success",
            organization_id = %session.organization_id(),
            user_id = %session.user_id(),
            session_id = %session.session_id(),
            trace_id = trace_id(&request_id),
            "security event"
        );
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    for cookie in cleared_session_cookies() {
        response.headers_mut().append(SET_COOKIE, cookie);
    }
    Ok(response)
}

/// The signed-in user.
///
/// The user, their organization, the business units they can read, their permissions, and the
/// organization's effective edition.
#[utoipa::path(
    get,
    path = "/v1/me",
    tag = "auth",
    operation_id = "getMe",
    responses(
        (status = 200, description = "The signed-in user, or the API key.", body = Me),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired, ended, or was revoked.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_me(ctx: AuthContext) -> Result<Response, ApiError> {
    let me = load_me(&ctx).await?;
    let mut response = axum::Json(me).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Reads `Me` in the caller's tenant transaction: the units the caller can read (archived ones
/// only with `business_units.manage`), with the membership role and the permissions held in each.
pub(crate) async fn load_me(ctx: &AuthContext) -> Result<Me, ApiError> {
    let mut tx = ctx.tenant_tx().await?;
    let organization = repo::organizations::current(&mut tx)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let user = match ctx.user_id() {
        Some(id) => Some(
            repo::users::get(&mut tx, id)
                .await?
                .ok_or(ApiError::Unauthenticated)?,
        ),
        None => None,
    };
    let api_key = match ctx.api_key_id() {
        Some(id) => Some(
            repo::api_keys::get(&mut tx, id)
                .await?
                .ok_or(ApiError::Unauthenticated)?,
        ),
        None => None,
    };
    let permissions = ctx.permissions();
    let sees_archived = permissions.has(OrgPermission::BusinessUnitsManage);
    let units =
        repo::business_units::list(&mut tx, &ctx.visible_business_units(), sees_archived).await?;
    let mut organization_grants: BTreeSet<OrgPermission> = permissions.organization().collect();
    // The key routes leave out archived units, so this one answer is theirs.
    if let Some(user) = &user {
        if mcp_keys::may_manage_own(&mut tx, user.id, user.org_role).await? {
            organization_grants.insert(OrgPermission::McpKeysManageOwn);
        } else {
            organization_grants.remove(&OrgPermission::McpKeysManageOwn);
        }
    }
    tx.commit().await?;

    let unit_grants = units
        .iter()
        .map(|unit| {
            (
                unit.id.to_string(),
                permissions
                    .in_unit(unit.id)
                    .into_iter()
                    .map(|p| p.as_str().to_owned())
                    .collect(),
            )
        })
        .collect();
    Ok(Me {
        edition: edition_name(ctx.effective_edition()),
        enterprise_modules: module_names(ctx.license().active_modules()),
        user: user.map(|user| MeUser {
            id: user.id.as_uuid(),
            email: user.email,
            display_name: user.display_name,
            org_role: org_role_name(user.org_role),
        }),
        api_key: api_key.map(|key| MeApiKey {
            id: key.id.as_uuid(),
            name: key.name,
            display_prefix: key.display_prefix,
            grant: crate::routes::api_keys::grant_body(key.grant),
        }),
        organization: MeOrganization {
            id: organization.id.as_uuid(),
            slug: organization.slug,
            name: organization.name,
        },
        business_units: units
            .into_iter()
            .map(|unit| MeBusinessUnit {
                id: unit.id.as_uuid(),
                role: ctx.memberships.get(&unit.id).copied().map(unit_role_name),
                archived: unit.is_archived(),
                name: unit.name,
                country_code: unit.country_code,
                currency_code: unit.currency_code,
                distance_unit: distance_name(unit.distance_unit),
                is_external_client: unit.is_external_client,
            })
            .collect(),
        permissions: MePermissions {
            organization: organization_grants
                .into_iter()
                .map(|p| p.as_str().to_owned())
                .collect(),
            business_units: unit_grants,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMAIL: &str = "ana.souza@example.com";
    const NAME: &str = "Ana Souza";

    fn me() -> Me {
        let unit_id = Uuid::new_v4();
        Me {
            edition: EditionName::Community,
            enterprise_modules: Vec::new(),
            user: Some(MeUser {
                id: Uuid::new_v4(),
                email: EMAIL.to_owned(),
                display_name: NAME.to_owned(),
                org_role: OrgRoleName::Owner,
            }),
            api_key: None,
            organization: MeOrganization {
                id: Uuid::new_v4(),
                slug: "acme".to_owned(),
                name: "Acme".to_owned(),
            },
            business_units: vec![MeBusinessUnit {
                id: unit_id,
                name: "Acme Brazil".to_owned(),
                country_code: "BR".to_owned(),
                currency_code: "BRL".to_owned(),
                distance_unit: DistanceUnitName::Km,
                is_external_client: false,
                archived: false,
                role: None,
            }],
            permissions: MePermissions {
                organization: vec!["organization.read".to_owned()],
                business_units: BTreeMap::from([(
                    unit_id.to_string(),
                    vec!["jobs.read".to_owned()],
                )]),
            },
        }
    }

    /// REL-08: `Debug` of the signed-in user shows IDs and the role, never the email or name.
    #[test]
    fn debug_of_me_user_never_shows_the_email_or_name() {
        let me = me();
        let user = format!("{:?}", me.user);
        assert!(!user.contains(EMAIL), "{user}");
        assert!(!user.contains("example.com"), "{user}");
        assert!(!user.contains(NAME), "{user}");
        assert!(
            user.contains(&me.user.as_ref().unwrap().id.to_string()),
            "{user}"
        );
        assert!(user.contains("Owner"), "{user}");
    }

    /// REL-08: `Debug` of the whole response never shows the email or name either.
    #[test]
    fn debug_of_me_never_shows_the_email_or_name() {
        let me = me();
        for rendered in [format!("{me:?}"), format!("{me:#?}")] {
            assert!(!rendered.contains(EMAIL), "{rendered}");
            assert!(!rendered.contains("example.com"), "{rendered}");
            assert!(!rendered.contains(NAME), "{rendered}");
            assert!(rendered.contains("organization.read"), "{rendered}");
        }
    }

    /// The JSON body still carries the email: redaction is for logs only.
    #[test]
    fn the_response_body_still_carries_the_email() {
        let body = serde_json::to_value(me()).unwrap();
        assert_eq!(body["user"]["email"], EMAIL);
        assert_eq!(body["user"]["display_name"], NAME);
    }
}
