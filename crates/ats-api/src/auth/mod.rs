//! Authentication for HTTP requests (spec §7.1, ADR 0003 §1-§3): the session cookie, the client
//! IP, the `Origin` check, and the [`AuthContext`] extractor.

pub mod csrf;
pub mod portal;
pub mod scope;

pub use scope::BusinessUnitScope;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use std::collections::BTreeMap;

use ats_core::analytics::AnalyticsSnapshot;
use ats_core::auth::OrgRole;
use ats_core::auth::api_keys::{self, ApiKeyPrincipal};
use ats_core::auth::mcp_keys::{self, McpKeyPrincipal};
use ats_core::auth::permissions::{
    ApiKeyGrant, AuthError, BusinessUnitFilter, BusinessUnitRole, OrgPermission, Permissions,
    UnitPermission,
};
use ats_core::auth::sessions::{self, SessionPrincipal, SessionToken, StaffPrincipal};
use ats_core::auth::team::Caller;
use ats_core::extensions::Edition;
use ats_core::extensions::license::{
    EnterpriseFeature, EnterpriseModule, LicenseGate, LicenseStatus,
};
use ats_core::extensions::pii::Viewer;
use ats_core::ids::{ApiKeyId, BusinessUnitId, OrganizationId, SessionId, UserId};
use ats_core::privacy::audit::Actor;
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::tenancy::{TenantScope, TenantTx};
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use ipnet::IpNet;
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::ApiError;
use crate::renamed;

/// The session cookie (spec §7.3). The `__Host-` prefix makes browsers require `Secure`,
/// `Path=/`, and no `Domain`.
pub const SESSION_COOKIE: &str = "__Host-veytor_session";
/// The name of the session cookie in 1.0.0, read until 2.0 and cleared with the new one.
pub const OLD_SESSION_COOKIE: &str = "__Host-talvoro_session";

/// The `Set-Cookie` values that store `token` and clear the 1.0.0 name (ADR 0019), to be
/// appended, never inserted. The cookie is: `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`,
/// no `Domain`, always, including on `localhost`.
pub fn session_cookie(token: &SessionToken) -> [HeaderValue; 2] {
    let [_, cleared_old] = cleared_session_cookies();
    let set = HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}={}; HttpOnly; Secure; SameSite=Lax; Path=/",
        token.cookie_value()
    ))
    .expect("a base64url token is a valid header value");
    [set, cleared_old]
}

/// The `Set-Cookie` values that clear the session cookie, under its new and its old name.
pub fn cleared_session_cookies() -> [HeaderValue; 2] {
    [
        HeaderValue::from_static(
            "__Host-veytor_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
        HeaderValue::from_static(
            "__Host-talvoro_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
    ]
}

/// Whether the request carries a cookie called `name`, well-formed or not.
pub(crate) fn cookie_named(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .any(|pair| {
            let pair = pair.trim();
            pair == name
                || pair
                    .split_once('=')
                    .is_some_and(|(cookie, _)| cookie.trim() == name)
        })
}

/// Whether the request carries either Veytor cookie (the staff session cookie or the
/// candidate portal cookie, §7.1): a Bearer key presented with one is mixed credentials
/// and authenticates nothing.
pub(crate) fn has_session_cookie(headers: &HeaderMap) -> bool {
    [
        SESSION_COOKIE,
        OLD_SESSION_COOKIE,
        portal::PORTAL_COOKIE,
        portal::OLD_PORTAL_COOKIE,
    ]
    .iter()
    .any(|name| cookie_named(headers, name))
}

/// The key of an `Authorization: Bearer <key>` header: `Ok(None)` without an
/// `Authorization` header, the presented key for exactly one Bearer header, and `Err` for
/// anything else (another scheme, several headers, a value that is not text), which
/// authenticates nothing.
pub(crate) fn bearer_key(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return if headers.contains_key(AUTHORIZATION) {
            Err(ApiError::Unauthenticated)
        } else {
            Ok(None)
        };
    };
    let value = value.to_str().map_err(|_| ApiError::Unauthenticated)?;
    match value.split_once(' ') {
        Some((scheme, key)) if scheme.eq_ignore_ascii_case("bearer") && !key.is_empty() => {
            Ok(Some(key))
        }
        _ => Err(ApiError::Unauthenticated),
    }
}

/// The Bearer resolution the `Origin` check (`crate::auth::csrf`) computed, kept in the
/// request's extensions so [`AuthContext`] uses the same lookup the check decided on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResolvedBearer(pub Option<ApiKeyPrincipal>);

/// Resolves the Bearer principal of §7.1 step 1, with no side effect: a request without
/// exactly one authenticating key, or with any Veytor cookie, has no Bearer principal.
/// Usage is never recorded here; [`AuthContext`] records it once the principal is
/// accepted at step 4.
pub(crate) async fn resolve_bearer(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<Option<ApiKeyPrincipal>, ApiError> {
    let Ok(Some(key)) = bearer_key(headers) else {
        return Ok(None);
    };
    if has_session_cookie(headers) {
        return Ok(None);
    }
    Ok(api_keys::resolve(&state.pool, key, state.clock.now()).await?)
}

/// Refuses a request with an `Authorization` header: `401 unauthenticated` before the body
/// is read (§7.1, mixed credentials and the public routes). On every route that sets or
/// clears the session cookie (sign-in, sign-out, accepting an invitation), so a request
/// that carries a Bearer key never touches a browser session. The `Origin` check runs
/// before this extractor, so a request with no or a foreign `Origin` still gets `403`.
pub struct NoBearer;

impl<S: Send + Sync> FromRequestParts<S> for NoBearer {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if parts.headers.contains_key(AUTHORIZATION) {
            return Err(ApiError::Unauthenticated);
        }
        Ok(Self)
    }
}

/// The header a client sets on a request it makes on its own, so that the
/// request reads the session without extending its idle expiry (spec §7.10).
pub const BACKGROUND_HEADER: &str = "x-veytor-background";
/// The name of [`BACKGROUND_HEADER`] in 1.0.0, accepted until 2.0.
pub const OLD_BACKGROUND_HEADER: &str = "x-talvoro-background";

/// Whether this request carries the background marker, honoured on a `GET` only.
pub fn background_read(parts: &Parts) -> bool {
    parts.method == axum::http::Method::GET
        && renamed::header(&parts.headers, BACKGROUND_HEADER, OLD_BACKGROUND_HEADER)
            == Some(b"1".as_slice())
}

/// The session token in the request's cookies, if one is present and well-formed.
pub fn session_token(headers: &HeaderMap) -> Option<SessionToken> {
    renamed::cookie(headers, SESSION_COOKIE, OLD_SESSION_COOKIE)
        .and_then(SessionToken::from_cookie_value)
}

/// The client's IP address: the socket peer, unless the peer is a trusted proxy
/// (`TRUSTED_PROXY_CIDRS`); then the rightmost `X-Forwarded-For` entry that is not itself a
/// trusted proxy (ADR 0003 §2). Entries left of it were written by the client and are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientIp(pub IpAddr);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |info| info.0.ip());
        Ok(ClientIp(client_ip(
            peer,
            &parts.headers,
            &state.auth.trusted_proxies,
        )))
    }
}

/// See [`ClientIp`].
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let canonical = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    let is_trusted = |ip: IpAddr| trusted.iter().any(|net| net.contains(&ip));
    let mut current = canonical(peer);
    if !is_trusted(current) {
        return current;
    }
    let entries: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .collect();
    for entry in entries.into_iter().rev() {
        let parsed = entry
            .parse::<IpAddr>()
            .ok()
            .or_else(|| entry.parse::<SocketAddr>().ok().map(|addr| addr.ip()));
        let Some(ip) = parsed.map(canonical) else {
            // Not an address: written by the client, not by a trusted proxy.
            return current;
        };
        current = ip;
        if !is_trusted(ip) {
            return ip;
        }
    }
    current
}

/// Who makes a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal {
    /// A signed-in user (cookie session).
    User { user_id: UserId, org_role: OrgRole },
    /// An API key (`Authorization: Bearer`).
    ApiKey {
        api_key_id: ApiKeyId,
        grant: ApiKeyGrant,
    },
}

/// The credential a request authenticated with.
#[derive(Debug, Clone)]
enum Credential {
    Session(SessionPrincipal),
    ApiKey(ApiKeyPrincipal),
    /// An MCP key: the principal is its user (ADR 0020 B1).
    McpKey(McpKeyPrincipal),
}

impl Credential {
    fn scope(&self) -> &TenantScope {
        match self {
            Self::Session(session) => session.scope(),
            Self::ApiKey(key) => &key.scope,
            Self::McpKey(key) => &key.scope,
        }
    }
}

/// The authenticated caller of one request, loaded on every request with no cache (ADR 0003
/// §1): who it is, its business unit roles, and the permissions the role matrix gives them
/// (spec §6). The only public way to open a [`TenantTx`].
///
/// Exactly one credential is accepted: the session cookie, or an API key in
/// `Authorization: Bearer` (§7.1). A request with both, a key that does not authenticate,
/// or an `Authorization` header of another scheme is `401 unauthenticated` on a route
/// that authenticates a session or a key.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub organization_id: OrganizationId,
    pub principal: Principal,
    /// The business unit role per unit: a member's memberships, or a business unit key's
    /// one unit. Empty for owners, admins, and organization-wide keys, who act in every unit.
    pub memberships: BTreeMap<BusinessUnitId, BusinessUnitRole>,
    /// Set for cookie sessions.
    pub session_id: Option<SessionId>,
    permissions: Permissions,
    credential: Credential,
    staff: Option<StaffPrincipal>,
    license: LicenseStatus,
    /// Whether the request came through `/mcp`, which the audit trail records (ADR 0020 B6).
    via_mcp: bool,
    pool: PgPool,
}

impl AuthContext {
    /// The organization the caller acts in.
    pub(crate) fn tenant_scope(&self) -> &ats_core::tenancy::TenantScope {
        self.credential.scope()
    }

    /// A transaction bound to the caller's organization.
    pub async fn tenant_tx(&self) -> Result<TenantTx, ApiError> {
        Ok(TenantTx::begin(&self.pool, self.credential.scope()).await?)
    }

    /// A transaction for writes that must see concurrent changes after a lock wait.
    pub(crate) async fn tenant_write_committed(&self) -> Result<TenantTx, ApiError> {
        Ok(TenantTx::begin_read_committed(&self.pool, self.credential.scope()).await?)
    }

    /// A snapshot for reads that assemble one response from several queries.
    pub(crate) async fn tenant_read_snapshot(&self) -> Result<TenantTx, ApiError> {
        Ok(TenantTx::begin_read_snapshot(&self.pool, self.credential.scope()).await?)
    }

    /// One writable snapshot for an export and its audit entry.
    pub(crate) async fn tenant_write_snapshot(&self) -> Result<TenantTx, ApiError> {
        Ok(TenantTx::begin_repeatable_read(&self.pool, self.credential.scope()).await?)
    }

    /// [`Self::tenant_write_snapshot`] with the bounded lock waits of [`Self::guarded_tx`].
    pub(crate) async fn guarded_snapshot_tx(
        &self,
        lock_timeout: std::time::Duration,
    ) -> Result<TenantTx, ApiError> {
        let scope = self.credential.scope();
        Ok(TenantTx::begin_guarded_snapshot(&self.pool, scope, lock_timeout).await?)
    }

    /// The read-only snapshot of one analytics request (ADR 0021 A1).
    pub(crate) async fn analytics_snapshot(
        &self,
        statement_timeout: std::time::Duration,
        lock_timeout: std::time::Duration,
    ) -> Result<AnalyticsSnapshot, ApiError> {
        Ok(AnalyticsSnapshot::begin(
            &self.pool,
            self.credential.scope(),
            statement_timeout,
            lock_timeout,
        )
        .await?)
    }

    /// Begins a guarded transaction (ADR 0007 §1): `READ COMMITTED` as its first statement, and
    /// every lock wait bounded by `lock_timeout`.
    pub async fn guarded_tx(
        &self,
        lock_timeout: std::time::Duration,
    ) -> Result<TenantTx, ApiError> {
        Ok(TenantTx::begin_guarded(&self.pool, self.credential.scope(), lock_timeout).await?)
    }

    /// The credential of this request, for the writes that re-read it under the organization
    /// lock (spec §7.5).
    /// `403 forbidden` for an MCP key, which reaches no team write.
    pub fn caller(&self) -> Result<Caller, ApiError> {
        match &self.credential {
            Credential::Session(session) => Ok(Caller::Session(session.clone())),
            Credential::ApiKey(key) => Ok(Caller::ApiKey(*key)),
            Credential::McpKey(_) => Err(ApiError::Forbidden),
        }
    }

    /// The MCP key that authenticated the request, or `None`.
    pub fn mcp_key_id(&self) -> Option<ApiKeyId> {
        match &self.credential {
            Credential::McpKey(key) => Some(key.api_key_id),
            _ => None,
        }
    }

    /// Marks a session request as made through `/mcp`.
    pub(crate) fn through_mcp(mut self) -> Self {
        self.via_mcp = true;
        self
    }

    /// The cookie session, or `None` for an API key or an MCP key.
    pub fn session(&self) -> Option<&SessionPrincipal> {
        match &self.credential {
            Credential::Session(session) => Some(session),
            Credential::ApiKey(_) | Credential::McpKey(_) => None,
        }
    }

    /// The staff principal minted by the cookie credential check.
    pub fn staff_principal(&self) -> Option<&StaffPrincipal> {
        self.staff.as_ref()
    }

    /// The organization's license as it was when the request was authenticated: one clock
    /// reading for the whole request (ADR 0003 §5, A3).
    pub fn license(&self) -> &LicenseStatus {
        &self.license
    }

    /// `enterprise` only while the organization's license is valid (spec §6.4).
    pub fn effective_edition(&self) -> Edition {
        self.license.effective_edition()
    }

    /// Whether the license allows `module` for this request.
    pub fn enterprise_module(&self, module: EnterpriseModule) -> bool {
        self.license.allows(EnterpriseFeature::Module(module))
    }

    /// The signed-in user, or `None` for an API key.
    pub fn user_id(&self) -> Option<UserId> {
        match self.principal {
            Principal::User { user_id, .. } => Some(user_id),
            Principal::ApiKey { .. } => None,
        }
    }

    /// The API key, or `None` for a signed-in user.
    pub fn api_key_id(&self) -> Option<ApiKeyId> {
        match self.principal {
            Principal::ApiKey { api_key_id, .. } => Some(api_key_id),
            Principal::User { .. } => None,
        }
    }

    /// Whether an API key authenticated the request.
    pub fn is_api_key(&self) -> bool {
        self.api_key_id().is_some()
    }

    /// The user a record names where a user is required (an invitation's inviter): the
    /// signed-in user, or the user who created the API key. Audit metadata only (§7.3):
    /// it never gives the key the creator's permissions.
    pub fn responsible_user(&self) -> UserId {
        match &self.credential {
            Credential::Session(session) => session.user_id(),
            Credential::ApiKey(key) => key.created_by,
            Credential::McpKey(key) => key.user_id,
        }
    }

    /// The caller as the compliance audit trail records it.
    pub fn actor(&self) -> Actor {
        match self.principal {
            Principal::User { user_id, .. } if self.via_mcp => Actor::UserViaMcp {
                user: user_id,
                api_key_id: self.mcp_key_id(),
            },
            Principal::User { user_id, .. } => Actor::User(user_id),
            Principal::ApiKey { api_key_id, .. } => Actor::ApiKey(api_key_id),
        }
    }

    /// The caller as a created record names it.
    pub fn created_by(&self) -> CreatedBy {
        match self.principal {
            Principal::User { user_id, .. } => CreatedBy::User(user_id),
            Principal::ApiKey { api_key_id, .. } => CreatedBy::ApiKey(api_key_id),
        }
    }

    /// The caller's permissions.
    pub fn permissions(&self) -> &Permissions {
        &self.permissions
    }

    /// `Ok` when the caller holds the organization permission, else `403 forbidden`.
    pub fn require(&self, permission: OrgPermission) -> Result<(), AuthError> {
        self.permissions.require(permission)
    }

    /// `Ok` for a user session, else `403 forbidden`: operations only a signed-in person
    /// may make (§7.3 self-service, and until S8a3 every §7.5 team operation that needs
    /// `users.manage`, S8a2 rule 2).
    pub fn require_user_session(&self) -> Result<(), AuthError> {
        if self.session().is_some() {
            Ok(())
        } else {
            Err(AuthError::Forbidden)
        }
    }

    /// `Ok` when the caller holds the permission in `business_unit`, else `403 forbidden`. The
    /// unit must already be known to belong to the caller's organization: a unit of another
    /// organization is `404 not-found`, which [`BusinessUnitScope`] (or the handler's own
    /// lookup) decides first. A business unit key sees no unit but its own, in its organization
    /// or another's: there it is `404 not-found` too, before every permission check (§7.2,
    /// item 15).
    pub fn require_in(
        &self,
        business_unit: BusinessUnitId,
        permission: UnitPermission,
    ) -> Result<(), AuthError> {
        if let Principal::ApiKey {
            grant: ApiKeyGrant::BusinessUnit {
                business_unit_id, ..
            },
            ..
        } = self.principal
            && business_unit_id != business_unit
        {
            return Err(AuthError::NotFound);
        }
        self.permissions.require_in(business_unit, permission)
    }

    /// The caller as the PII masker sees it (spec §9.1): its business unit role per unit, a
    /// business unit key's one unit included.
    pub fn viewer(&self) -> Viewer<'_> {
        Viewer::new(&self.memberships)
    }

    /// The business units the caller may read.
    pub fn visible_business_units(&self) -> BusinessUnitFilter {
        self.permissions.visible_business_units()
    }

    /// The context of an authenticated session: loads the user's memberships in a tenant
    /// transaction and applies the role matrix.
    pub(crate) async fn for_session(
        session: SessionPrincipal,
        staff: Option<StaffPrincipal>,
        pool: PgPool,
        license: LicenseStatus,
    ) -> Result<Self, ApiError> {
        if staff.as_ref().is_some_and(|principal| {
            principal.organization_id() != session.organization_id()
                || principal.session_id() != session.session_id()
                || principal.user_id() != session.user_id()
        }) {
            return Err(ApiError::Unauthenticated);
        }
        let mut memberships = match session.org_role() {
            // Owners and admins act in every unit; any stored membership is ignored.
            OrgRole::Owner | OrgRole::Admin => BTreeMap::new(),
            OrgRole::Member => {
                let mut tx = TenantTx::begin(&pool, session.scope()).await?;
                let memberships = repo::memberships::for_user(&mut tx, session.user_id()).await?;
                tx.commit().await?;
                memberships
            }
        };
        let permissions = Permissions::for_licensed_user(
            session.org_role(),
            &mut memberships,
            license.allows(EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo)),
        );
        Ok(Self {
            organization_id: session.organization_id(),
            principal: Principal::User {
                user_id: session.user_id(),
                org_role: session.org_role(),
            },
            permissions,
            memberships,
            session_id: Some(session.session_id()),
            credential: Credential::Session(session),
            staff,
            license,
            via_mcp: false,
            pool,
        })
    }

    /// This user's context with the role and memberships read again under the authorization
    /// locks of a write, which may differ from those the request arrived with (ADR 0007 §1).
    pub(crate) fn with_locked_access(
        &self,
        role: OrgRole,
        mut memberships: BTreeMap<BusinessUnitId, BusinessUnitRole>,
    ) -> Self {
        let mut ctx = self.clone();
        if let Principal::User { user_id, .. } = self.principal {
            if matches!(role, OrgRole::Owner | OrgRole::Admin) {
                memberships.clear();
            }
            ctx.permissions = Permissions::for_licensed_user(
                role,
                &mut memberships,
                self.license
                    .allows(EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo)),
            );
            ctx.memberships = memberships;
            ctx.principal = Principal::User {
                user_id,
                org_role: role,
            };
        }
        ctx
    }

    /// The context of an authenticated API key: its grant, through the role matrix (§6.2).
    pub(crate) fn for_api_key(key: ApiKeyPrincipal, pool: PgPool, license: LicenseStatus) -> Self {
        let memberships = match key.grant {
            ApiKeyGrant::OrganizationAdmin => BTreeMap::new(),
            ApiKeyGrant::BusinessUnit {
                business_unit_id,
                role,
            } => BTreeMap::from([(business_unit_id, role)]),
        };
        Self {
            organization_id: key.organization_id(),
            principal: Principal::ApiKey {
                api_key_id: key.api_key_id,
                grant: key.grant,
            },
            // Decided here, so no route can give a relay key a permission (ADR 0016 A7).
            permissions: if key.inbound_email_relay {
                Permissions::none()
            } else {
                Permissions::for_api_key(&key.grant)
            },
            memberships,
            session_id: None,
            credential: Credential::ApiKey(key),
            staff: None,
            license,
            via_mcp: false,
            pool,
        }
    }

    /// The context of an authenticated MCP key: its user, with the role and memberships as
    /// they are at this request.
    pub(crate) async fn for_mcp_key(
        key: McpKeyPrincipal,
        pool: PgPool,
        license: LicenseStatus,
    ) -> Result<Self, ApiError> {
        let mut memberships = match key.org_role {
            OrgRole::Owner | OrgRole::Admin => BTreeMap::new(),
            OrgRole::Member => {
                let mut tx = TenantTx::begin(&pool, &key.scope).await?;
                let memberships = repo::memberships::for_user(&mut tx, key.user_id).await?;
                tx.commit().await?;
                memberships
            }
        };
        let permissions = Permissions::for_licensed_user(
            key.org_role,
            &mut memberships,
            license.allows(EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo)),
        );
        Ok(Self {
            organization_id: key.organization_id(),
            principal: Principal::User {
                user_id: key.user_id,
                org_role: key.org_role,
            },
            permissions,
            memberships,
            session_id: None,
            credential: Credential::McpKey(key),
            staff: None,
            license,
            via_mcp: true,
            pool,
        })
    }
}

/// The Bearer principal the request carries: the one the `Origin` check resolved and kept
/// in the extensions for an unsafe request on a route that accepts a key, or a fresh
/// resolution with no side effect (safe methods, and extractors used without the layer).
async fn presented_bearer(
    parts: &Parts,
    state: &AppState,
) -> Result<Option<ApiKeyPrincipal>, ApiError> {
    match parts.extensions.get::<ResolvedBearer>() {
        Some(ResolvedBearer(key)) => Ok(*key),
        None => resolve_bearer(&parts.headers, state).await,
    }
}

/// The Bearer principal of a request to `/mcp`: an MCP key, or an organization key, which the
/// route refuses with `403 scope-required` after authentication (MCP spec §6.1).
#[derive(Debug, Clone)]
pub(crate) enum McpBearer {
    Organization,
    Mcp(McpKeyPrincipal),
}

/// What the `Origin` check resolved for `/mcp`, kept in the request's extensions.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedMcpBearer(pub Option<McpBearer>);

/// [`resolve_bearer`] for `/mcp`, the one route where an MCP key is a key.
pub(crate) async fn resolve_mcp_bearer(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<Option<McpBearer>, ApiError> {
    let Ok(Some(key)) = bearer_key(headers) else {
        return Ok(None);
    };
    if has_session_cookie(headers) {
        return Ok(None);
    }
    let now = state.clock.now();
    if api_keys::resolve(&state.pool, key, now).await?.is_some() {
        return Ok(Some(McpBearer::Organization));
    }
    Ok(mcp_keys::resolve(&state.pool, key, now)
        .await?
        .map(McpBearer::Mcp))
}

/// Writes the guarded session activity extension after the session was accepted as the
/// request's principal (§7.1 step 4). A failed extension (a lock wait that timed out, a
/// database error) is logged and never changes the response: the session was already
/// resolved, and the guarded write itself refuses an expired session.
async fn extend_accepted_session(state: &AppState, session: &SessionPrincipal) {
    if let Err(err) = sessions::extend_guarded(
        &state.pool,
        session,
        state.clock.as_ref(),
        &state.auth.sessions,
        state.lock_timeout,
    )
    .await
    {
        tracing::warn!(
            error = ?crate::safe_cause::of(&err),
            "the session's activity was not recorded"
        );
    }
}

impl FromRequestParts<AppState> for AuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let ctx = AuthContext::authenticate(parts, state).await?;
        ctx.refuse_relay_key()?;
        Ok(ctx)
    }
}

impl AuthContext {
    /// The unit whose inbound relay key authenticated the request.
    pub(crate) fn relay_key_unit(&self) -> Option<BusinessUnitId> {
        match (&self.credential, &self.principal) {
            (
                Credential::ApiKey(key),
                Principal::ApiKey {
                    grant:
                        ApiKeyGrant::BusinessUnit {
                            business_unit_id, ..
                        },
                    ..
                },
            ) if key.inbound_email_relay => Some(*business_unit_id),
            _ => None,
        }
    }

    /// `403 forbidden` for the inbound relay key, which reaches one operation only, also where
    /// that operation asks for no permission.
    fn refuse_relay_key(&self) -> Result<(), ApiError> {
        match &self.credential {
            Credential::ApiKey(key) if key.inbound_email_relay => Err(ApiError::Forbidden),
            _ => Ok(()),
        }
    }

    /// Authentication alone, the inbound relay key included. Only the inbound email route
    /// takes this instead of the extractor.
    pub(crate) async fn authenticate(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, ApiError> {
        if parts.headers.contains_key(AUTHORIZATION) {
            // Step 3 (§7.1): a Bearer header that does not authenticate a valid key — an
            // unknown, revoked, or expired key, a stored grant outside §5.5, a key with a
            // Veytor cookie, another scheme — is `401`. The `Origin` check (step 2) has
            // already run in the CSRF layer for an unsafe method.
            let key = presented_bearer(parts, state)
                .await?
                .ok_or(ApiError::Unauthenticated)?;
            // Step 4: the key is accepted as the request's principal, so its use is
            // recorded now (at most once a minute), before the handler's permission
            // checks. Principal resolution above wrote nothing.
            // A failed write is logged and never changes the response: the key is
            // already accepted, and the use is recorded by the next due request.
            if let Err(err) = api_keys::record_use(&state.pool, &key, state.clock.now()).await {
                tracing::warn!(
                    error = ?crate::safe_cause::of(&err),
                    organization_id = %key.organization_id(),
                    api_key_id = %key.api_key_id,
                    "the key's use was not recorded"
                );
            }
            return Ok({
                let license = state.license_status(key.organization_id());
                AuthContext::for_api_key(key, state.pool.clone(), license)
            });
        }
        let Some(token) = session_token(&parts.headers) else {
            return Err(ApiError::Unauthenticated);
        };
        // Resolution writes nothing (§7.1 steps 1 and 4): the session is accepted here,
        // and only then does the guarded extension run, in its own transaction.
        let (session, staff) = sessions::resolve(&state.pool, &token, state.clock.now())
            .await?
            .ok_or(ApiError::Unauthenticated)?;
        let ctx = {
            let license = state.license_status(session.organization_id());
            Self::for_session(session, staff, state.pool.clone(), license).await?
        };
        // A GET the client made on its own (a live-board refetch) carries the background
        // marker: it reads the session without moving its idle expiry (spec §7.10).
        if !background_read(parts)
            && let Some(session) = ctx.session()
        {
            extend_accepted_session(state, session).await;
        }
        Ok(ctx)
    }
}

/// The caller of an operation with a final credential check under a lock (spec §7.1 order of
/// checks, step 4; ADR 0007 §1): the key operations of spec §7.7.
///
/// It authenticates exactly as [`AuthContext`] does, but resolves the credential with no
/// side effect: the session's last activity time and idle expiry are not extended here, and
/// a key's use is not recorded here. The handler re-checks the session on its locked row and
/// then calls [`DeferredSession::extend`], so a request that answers `401` at that check
/// leaves them as they were. An API key never holds `api_keys.manage`, so the handlers
/// answer it `403` from this context before any lock — and record no use either (§7.7,
/// item 13).
#[derive(Debug, Clone)]
pub struct DeferredSession(pub AuthContext);

impl FromRequestParts<AppState> for DeferredSession {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if parts.headers.contains_key(AUTHORIZATION) {
            let key = presented_bearer(parts, state)
                .await?
                .ok_or(ApiError::Unauthenticated)?;
            let ctx = {
                let license = state.license_status(key.organization_id());
                AuthContext::for_api_key(key, state.pool.clone(), license)
            };
            ctx.refuse_relay_key()?;
            return Ok(Self(ctx));
        }
        let Some(token) = session_token(&parts.headers) else {
            return Err(ApiError::Unauthenticated);
        };
        let (session, staff) = sessions::resolve(&state.pool, &token, state.clock.now())
            .await?
            .ok_or(ApiError::Unauthenticated)?;
        Ok(Self({
            let license = state.license_status(session.organization_id());
            AuthContext::for_session(session, staff, state.pool.clone(), license).await?
        }))
    }
}

impl DeferredSession {
    /// Records that the request's credential was accepted: a key's use (at most once a minute)
    /// or a session's activity, each in a transaction of its own that never holds the
    /// organization lock (§7.1 step 4, ADR 0007 §1). Call it only after the final credential
    /// check passed: a request that answers `401` there records nothing.
    pub async fn record_accepted(&self, state: &AppState) {
        match &self.0.credential {
            Credential::Session(session) => {
                extend_accepted_session(state, session).await;
            }
            // No route that takes this extractor accepts an MCP key.
            Credential::McpKey(_) => {}
            Credential::ApiKey(key) => {
                if let Err(err) = api_keys::record_use(&state.pool, key, state.clock.now()).await {
                    tracing::warn!(
                        error = ?crate::safe_cause::of(&err),
                        organization_id = %key.organization_id(),
                        api_key_id = %key.api_key_id,
                        "the key's use was not recorded"
                    );
                }
            }
        }
    }

    /// Writes activity after the handler's final check accepted the session. For an API
    /// key there is no session to extend. A failed extension is logged and does not change
    /// the response.
    pub async fn extend(&self, state: &AppState) {
        if let Some(session) = self.0.session() {
            extend_accepted_session(state, session).await;
        }
    }
}

/// The session of a request that may or may not be signed in: `None` without a cookie or with
/// one that no longer authenticates. Used by sign-out, which succeeds either way.
pub async fn optional_session(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<Option<AuthContext>, ApiError> {
    let Some(token) = session_token(headers) else {
        return Ok(None);
    };
    let now = state.clock.now();
    // Resolution only: sign-out ends the session, so extending its activity first would
    // be a pointless write (and a lock wait) on a row about to be deleted.
    match sessions::resolve(&state.pool, &token, now).await? {
        Some((session, staff)) => Ok(Some({
            let license = state.license_status(session.organization_id());
            AuthContext::for_session(session, staff, state.pool.clone(), license).await?
        })),
        None => Ok(None),
    }
}

/// What a live board stream re-checks every check interval (spec §7.10): the
/// session, without touching it, and the permission on the board's unit.
#[derive(Clone)]
pub struct StreamGuard {
    pool: PgPool,
    token: SessionToken,
    unit: BusinessUnitId,
    job: ats_core::ids::JobId,
    clock: std::sync::Arc<dyn ats_core::ai::Clock>,
    license: std::sync::Arc<dyn LicenseGate>,
}

impl StreamGuard {
    pub fn new(
        pool: PgPool,
        token: SessionToken,
        unit: BusinessUnitId,
        job: ats_core::ids::JobId,
        clock: std::sync::Arc<dyn ats_core::ai::Clock>,
        license: std::sync::Arc<dyn LicenseGate>,
    ) -> Self {
        Self {
            pool,
            token,
            unit,
            job,
            clock,
            license,
        }
    }

    /// Whether the stream may continue: the session still exists and is within
    /// its absolute and idle expiry, the user and membership are active, the
    /// unit is readable, and the role still grants `applications.read`. Reads
    /// only; it never extends the session.
    pub async fn still_authorized(&self) -> bool {
        let Ok(Some((session, staff))) =
            sessions::resolve(&self.pool, &self.token, self.clock.now()).await
        else {
            return false;
        };
        let license = self
            .license
            .status(session.organization_id(), self.clock.now());
        let Ok(ctx) = AuthContext::for_session(session, staff, self.pool.clone(), license).await
        else {
            return false;
        };
        let Ok(mut tx) = ctx.tenant_tx().await else {
            return false;
        };
        let unit = repo::business_units::get(&mut tx, self.unit).await;
        let job = repo::jobs::get(&mut tx, self.unit, self.job).await;
        let _ = tx.commit().await;
        let (Ok(unit), Ok(job)) = (unit, job) else {
            return false;
        };
        if job.is_none() {
            return false;
        }
        scope::live_unit(ctx.permissions(), unit).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_authenticated_staff_session_has_a_staff_principal() {
        use ats_core::testing::{self, TestDatabase};

        let database = TestDatabase::create().await;
        let pool = ats_core::db::connect(&database.settings()).await.unwrap();
        ats_core::db::migrate(&pool).await.unwrap();
        let (organization, _) = testing::create_organization(&pool, "staff-principal").await;
        let user = testing::insert_user(
            &pool,
            organization,
            "staff@example.test",
            OrgRole::Admin,
            None,
        )
        .await;
        let now = "2026-01-01T00:00:00Z".parse().unwrap();
        let token = testing::insert_session(&pool, organization, user, now).await;
        let (session, staff) = sessions::resolve(&pool, &token, now)
            .await
            .unwrap()
            .unwrap();

        let key = ApiKeyPrincipal {
            scope: *session.scope(),
            api_key_id: ApiKeyId::new(),
            grant: ApiKeyGrant::OrganizationAdmin,
            created_by: user,
            inbound_email_relay: false,
        };
        let key_context = AuthContext::for_api_key(
            key,
            pool.clone(),
            LicenseStatus::community_build(jiff::Timestamp::now()),
        );
        assert!(key_context.staff_principal().is_none());
        assert!(key_context.session().is_none());

        let session_context = AuthContext::for_session(
            session,
            staff,
            pool,
            LicenseStatus::community_build(jiff::Timestamp::now()),
        )
        .await
        .unwrap();
        let principal = session_context.staff_principal().unwrap();
        assert_eq!(principal.user_id(), user);
        assert_eq!(principal.organization_id(), organization);
    }

    #[tokio::test]
    async fn invitation_acceptance_and_sign_in_pass_the_authenticated_user_to_staff_context() {
        use ats_core::ai::ManualClock;
        use ats_core::auth::SessionSettings;
        use ats_core::auth::invitations::{self, Acceptance};
        use ats_core::auth::password::Argon2Passwords;
        use ats_core::auth::sign_in::{SignInAttempt, SignInService};
        use ats_core::extensions::license::CommunityLicenseGate;
        use ats_core::secret::Secret;
        use ats_core::testing::{self, TestDatabase};
        use std::sync::Arc;
        use std::time::Duration;

        let database = TestDatabase::create().await;
        let pool = ats_core::db::connect(&database.settings()).await.unwrap();
        ats_core::db::migrate(&pool).await.unwrap();
        let (organization, _) = testing::create_organization(&pool, "staff-credentials").await;
        let owner = testing::insert_user(
            &pool,
            organization,
            "owner@example.test",
            OrgRole::Owner,
            None,
        )
        .await;
        let at = "2026-01-01T00:00:00Z".parse().unwrap();
        let email = "invited@example.test";
        let (_, token) =
            testing::insert_invitation(&pool, organization, owner, email, OrgRole::Admin, &[], at)
                .await;
        let password = "a valid test password 123";
        let passwords = Arc::new(Argon2Passwords::new());
        let sessions = SessionSettings::default();
        let accepted = invitations::accept(
            &pool,
            passwords.clone(),
            &sessions,
            &CommunityLicenseGate,
            Acceptance {
                token,
                display_name: "Invited Admin".into(),
                password: Secret::new(password.into()),
            },
            &ManualClock::new(at),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let invited = accepted.principal.user_id();
        assert_ne!(invited, owner);
        let context = AuthContext::for_session(
            accepted.principal,
            accepted.staff_principal,
            pool.clone(),
            LicenseStatus::community_build(jiff::Timestamp::now()),
        )
        .await
        .unwrap();
        assert_eq!(context.staff_principal().unwrap().user_id(), invited);

        let signed_in = SignInService::new(pool.clone(), passwords, sessions)
            .sign_in(
                SignInAttempt {
                    organization_slug: "staff-credentials".into(),
                    email: email.into(),
                    password: Secret::new(password.into()),
                    client_ip: "192.0.2.1".parse().unwrap(),
                },
                at,
            )
            .await
            .unwrap();
        let context = AuthContext::for_session(
            signed_in.principal,
            signed_in.staff_principal,
            pool,
            LicenseStatus::community_build(jiff::Timestamp::now()),
        )
        .await
        .unwrap();
        assert_eq!(context.staff_principal().unwrap().user_id(), invited);
        assert_eq!(
            context.staff_principal().unwrap().organization_id(),
            organization
        );
    }

    fn xff(values: &[&'static str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append("x-forwarded-for", HeaderValue::from_static(value));
        }
        headers
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn forwarded_for_is_ignored_unless_the_peer_is_trusted() {
        let trusted: Vec<IpNet> = vec!["10.0.0.0/8".parse().unwrap()];
        let headers = xff(&["203.0.113.9"]);
        assert_eq!(
            client_ip(ip("198.51.100.1"), &headers, &trusted),
            ip("198.51.100.1")
        );
        assert_eq!(
            client_ip(ip("198.51.100.1"), &headers, &[]),
            ip("198.51.100.1")
        );
    }

    #[test]
    fn the_rightmost_untrusted_entry_is_the_client() {
        let trusted: Vec<IpNet> = vec!["10.0.0.0/8".parse().unwrap()];
        // The client spoofed the first entry; the proxy appended the real address.
        let headers = xff(&["192.0.2.66, 203.0.113.9", "10.0.0.7"]);
        assert_eq!(
            client_ip(ip("10.0.0.5"), &headers, &trusted),
            ip("203.0.113.9")
        );
        // Every entry is a trusted proxy: the leftmost is the best answer.
        let headers = xff(&["10.0.0.9, 10.0.0.8"]);
        assert_eq!(
            client_ip(ip("10.0.0.5"), &headers, &trusted),
            ip("10.0.0.9")
        );
        // No header: the proxy itself.
        assert_eq!(
            client_ip(ip("10.0.0.5"), &xff(&[]), &trusted),
            ip("10.0.0.5")
        );
        // Garbage stops the walk at the last trusted hop.
        let headers = xff(&["203.0.113.9, garbage, 10.0.0.8"]);
        assert_eq!(
            client_ip(ip("10.0.0.5"), &headers, &trusted),
            ip("10.0.0.8")
        );
        // IPv4-mapped peers count as IPv4.
        let headers = xff(&["203.0.113.9"]);
        assert_eq!(
            client_ip(ip("::ffff:10.0.0.5"), &headers, &trusted),
            ip("203.0.113.9")
        );
    }

    #[test]
    fn session_tokens_are_read_from_any_cookie_header() {
        let token = SessionToken::generate();
        let mut headers = HeaderMap::new();
        headers.append(COOKIE, HeaderValue::from_static("theme=dark"));
        headers.append(
            COOKIE,
            HeaderValue::from_str(&format!("a=b; {SESSION_COOKIE}={}", token.cookie_value()))
                .unwrap(),
        );
        assert_eq!(session_token(&headers), Some(token));
        let mut headers = HeaderMap::new();
        headers.append(
            COOKIE,
            HeaderValue::from_static("__Host-veytor_session=bad"),
        );
        assert!(session_token(&headers).is_none());
    }

    #[test]
    fn the_cookie_has_exactly_the_required_attributes() {
        let token = SessionToken::generate();
        let [cookie, _] = session_cookie(&token);
        assert_eq!(
            cookie.to_str().unwrap(),
            format!(
                "__Host-veytor_session={}; HttpOnly; Secure; SameSite=Lax; Path=/",
                token.cookie_value()
            )
        );
        assert!(
            !cleared_session_cookies()
                .iter()
                .any(|cookie| cookie.to_str().unwrap().contains("Domain"))
        );
    }

    #[test]
    fn only_one_bearer_header_with_a_key_is_a_presented_key() {
        let one = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.append(AUTHORIZATION, HeaderValue::from_static(value));
            headers
        };
        assert_eq!(bearer_key(&one("Bearer tlv_x")).unwrap(), Some("tlv_x"));
        assert_eq!(bearer_key(&one("bearer tlv_x")).unwrap(), Some("tlv_x"));
        assert_eq!(bearer_key(&HeaderMap::new()).unwrap(), None);
        for bad in ["Basic abc", "Bearer", "Bearer ", "tlv_x", ""] {
            assert!(
                matches!(bearer_key(&one(bad)), Err(ApiError::Unauthenticated)),
                "{bad:?}"
            );
        }
        let mut two = HeaderMap::new();
        two.append(AUTHORIZATION, HeaderValue::from_static("Bearer tlv_x"));
        two.append(AUTHORIZATION, HeaderValue::from_static("Bearer tlv_y"));
        assert!(matches!(bearer_key(&two), Err(ApiError::Unauthenticated)));
    }

    #[test]
    fn either_session_cookie_makes_mixed_credentials() {
        let with_cookie = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.append(COOKIE, HeaderValue::from_static(value));
            headers
        };
        for value in [
            "__Host-veytor_session=abc",
            "theme=dark; __Host-veytor_portal=abc",
            "__Host-veytor_portal",
            "__Host-talvoro_session=abc",
            "__Host-talvoro_portal=abc",
        ] {
            assert!(has_session_cookie(&with_cookie(value)), "{value}");
        }
        for value in [
            "theme=dark",
            "__Host-veytor_session_other=abc",
            "__Host-veytor_portal2=abc",
        ] {
            assert!(!has_session_cookie(&with_cookie(value)), "{value}");
        }
        assert!(!has_session_cookie(&HeaderMap::new()));
    }
}
