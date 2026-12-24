//! Looking up and accepting an invitation by its token (spec §7.5, ADR 0003 §1, §3).
//!
//! The person who opens an invitation link is not signed in, so the invitation is found by the
//! SHA-256 of its token in system scope ([`lookup`], and the first step of [`accept`]). Accepting
//! then runs in the invitation's own tenant transaction: it marks the invitation accepted (only
//! while it is pending, unexpired, and its token is still the current one), creates the active
//! user with the intended role and memberships, and starts their session, all or nothing.
//!
//! Every invalid token (unknown, expired, accepted, revoked, or replaced by a resend) gets the
//! same [`AcceptError::InvalidToken`].

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::Timestamp;
use sqlx::{PgPool, Row};

use crate::ai::Clock;

use crate::auth::link_token::LinkToken;
use crate::auth::password::PasswordHasher;
use crate::auth::permissions::{BusinessUnitRole, NotGrantable};
use crate::auth::sessions::{SessionPrincipal, SessionToken, StaffPrincipal, expiries};
use crate::auth::validate::{self, Invalid};
use crate::auth::{OrgRole, SessionSettings};
use crate::db::DbError;
use crate::extensions::license::{EnterpriseFeature, EnterpriseModule, LicenseGate, LicenseStatus};
use crate::ids::{BusinessUnitId, InvitationId, OrganizationId, SessionId, UserId};
use crate::repo;
use crate::repo::micros;
use crate::repo::sessions::NewSession;
use crate::repo::users::{InsertError, NewUser};
use crate::secret::Secret;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How long an invitation link works after it is sent (spec §5.6).
pub const VALIDITY: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

/// The path of the page that accepts an invitation. The token goes in the fragment.
pub const ACCEPT_PATH: &str = "/auth/accept-invitation";

/// When a link sent at `sent_at` stops working.
pub fn expiry(sent_at: Timestamp) -> Timestamp {
    crate::ai::clock::add(sent_at, VALIDITY)
}

/// What the acceptance page shows before the person sets a password. `Debug` never shows the
/// email.
#[derive(Clone, PartialEq, Eq)]
pub struct InvitationPreview {
    pub organization_name: String,
    pub organization_slug: String,
    /// Personal data: never log it.
    pub email: String,
}

impl std::fmt::Debug for InvitationPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvitationPreview")
            .field("organization_slug", &self.organization_slug)
            .field("email", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// A pending, unexpired invitation found by its token in system scope.
struct Found {
    id: InvitationId,
    organization_id: OrganizationId,
    email: String,
    org_role: OrgRole,
    organization_name: String,
    organization_slug: String,
}

const FIND: &str = "\
SELECT i.id, i.organization_id, i.email, i.org_role, o.name, o.slug
FROM invitations i
JOIN organizations o ON o.id = i.organization_id
WHERE i.token_hash = $1 AND i.accepted_at IS NULL AND i.revoked_at IS NULL
  AND i.expires_at > to_timestamp($2::float8 / 1000000)";

/// System scope: the pending, unexpired invitation whose current token is `token`.
async fn find(pool: &PgPool, token: &LinkToken, now: Timestamp) -> Result<Option<Found>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(FIND)
        .bind(&token.hash()[..])
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let role: String = row.try_get("org_role")?;
    let Some(org_role) = OrgRole::parse(&role) else {
        return Ok(None);
    };
    Ok(Some(Found {
        id: InvitationId::from_uuid(row.try_get("id")?),
        organization_id: OrganizationId::from_uuid(row.try_get("organization_id")?),
        email: row.try_get("email")?,
        org_role,
        organization_name: row.try_get("name")?,
        organization_slug: row.try_get("slug")?,
    }))
}

/// System scope: what the invitation of `token` shows, or `None` when the token is invalid
/// (unknown, expired, accepted, revoked, or replaced). Changes nothing.
pub async fn lookup(
    pool: &PgPool,
    token: &LinkToken,
    now: Timestamp,
) -> Result<Option<InvitationPreview>, DbError> {
    Ok(find(pool, token, now)
        .await?
        .map(|found| InvitationPreview {
            organization_name: found.organization_name,
            organization_slug: found.organization_slug,
            email: found.email,
        }))
}

/// An acceptance. The password never leaves its [`Secret`]; `Debug` shows nothing of it.
pub struct Acceptance {
    pub token: LinkToken,
    /// Personal data: never log it.
    pub display_name: String,
    pub password: Secret<String>,
}

impl std::fmt::Debug for Acceptance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Acceptance([REDACTED])")
    }
}

/// One invalid field of an acceptance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptField {
    DisplayName,
    Password,
}

/// Why an acceptance failed. Carries IDs only, safe to log.
#[derive(Debug, thiserror::Error)]
pub enum AcceptError {
    /// The token is unknown, expired, accepted, revoked, or replaced.
    #[error("the invitation token is not valid")]
    InvalidToken,
    /// A field is invalid. Nothing changed and the invitation still works.
    #[error("the acceptance is invalid")]
    Invalid(Vec<(AcceptField, Invalid)>),
    /// The organization has had a user with this email since the invitation was sent.
    #[error("the email is already in use in this organization")]
    EmailTaken { organization_id: OrganizationId },
    /// The license does not allow the invitation's Enterprise role (ADR 0003 A4).
    #[error("the invitation requires an Enterprise feature")]
    EnterpriseFeature,
    /// The invitation intended a `client_reviewer` membership and no grant is left: its unit is
    /// archived or is no longer an external client (ADR 0003 A4). Nothing is created and
    /// the invitation stays valid. `422 memberships.archived_unit`.
    #[error("a reviewer membership of the invitation can no longer be granted")]
    ReviewerGrantLost,
    #[error("hashing the password failed")]
    Hashing,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for AcceptError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err.into())
    }
}

/// An accepted invitation: the new user's session token (for the cookie only) and principal.
#[derive(Debug)]
pub struct AcceptedInvitation {
    pub invitation_id: InvitationId,
    pub token: SessionToken,
    pub principal: SessionPrincipal,
    pub staff_principal: Option<StaffPrincipal>,
    /// The license status the grant was decided under, for the response built from it.
    pub license: LicenseStatus,
}

/// The memberships an invitation still grants at acceptance: none for owners and admins, and
/// for members those whose unit is still active, with a role the license grants in that unit
/// ([`BusinessUnitRole::grantable_in`]: `client_reviewer` only with `white_label_rpo` and in a
/// unit that is still an external client). A unit archived since the invitation was sent
/// refuses new memberships, so its membership is dropped rather than failing the acceptance,
/// except when nothing is left and the invitation intended a `client_reviewer` grant: the member
/// would get the `member` row, which a reviewer must not hold (ADR 0003 A4). That case is
/// [`AcceptError::ReviewerGrantLost`].
async fn grantable_memberships(
    tx: &mut TenantTx,
    org_role: OrgRole,
    intended: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
    white_label_rpo: bool,
) -> Result<BTreeMap<BusinessUnitId, BusinessUnitRole>, AcceptError> {
    let mut granted = BTreeMap::new();
    if org_role != OrgRole::Member || intended.is_empty() {
        return Ok(granted);
    }
    // One statement for the whole list, however long it is (spec §7.5, bounded work).
    let ids: Vec<BusinessUnitId> = intended.keys().copied().collect();
    for unit in repo::business_units::get_many(tx, &ids).await? {
        let role = intended[&unit.id];
        match role.grantable_in(white_label_rpo, unit.is_external_client) {
            Err(NotGrantable::EnterpriseOnly) => return Err(AcceptError::EnterpriseFeature),
            Ok(()) if !unit.is_archived() => {
                granted.insert(unit.id, role);
            }
            Ok(()) | Err(NotGrantable::NotExternalClient) => {}
        }
    }
    // A member left with no membership gets the `member` row, which a reviewer must not hold
    // (ADR 0003 A4): refuse instead of creating that user.
    if granted.is_empty()
        && intended
            .values()
            .any(|r| *r == BusinessUnitRole::ClientReviewer)
    {
        return Err(AcceptError::ReviewerGrantLost);
    }
    Ok(granted)
}

/// Accepts the invitation of `acceptance.token` at `now`: creates the active user with the
/// intended role and memberships, signs them in, and marks the invitation accepted, in one
/// transaction of the invitation's organization. On any error nothing changes and a valid
/// invitation keeps working.
///
/// The transaction is guarded (spec §7.5, ADR 0007 §1): `READ COMMITTED`, every lock wait bounded
/// by `lock_timeout` ([`DbError::LockTimeout`]), and expiry judged on a clock reading taken after
/// the organization lock, never on the reading taken before the password was hashed and the lock
/// was waited for. That reading is the one the conditional consume, the user, and the session use.
///
/// The license is different: it is read once, when the acceptance starts, and that one status
/// decides the grant and comes back for the response (ADR 0003 §5, A3).
pub async fn accept(
    pool: &PgPool,
    passwords: Arc<dyn PasswordHasher>,
    sessions: &SessionSettings,
    license: &dyn LicenseGate,
    acceptance: Acceptance,
    clock: &dyn Clock,
    lock_timeout: std::time::Duration,
) -> Result<AcceptedInvitation, AcceptError> {
    let found = find(pool, &acceptance.token, clock.now())
        .await?
        .ok_or(AcceptError::InvalidToken)?;
    let license = license.status(found.organization_id, clock.now());
    let mut invalid = Vec::new();
    let display_name = validate::name(&acceptance.display_name)
        .map_err(|reason| invalid.push((AcceptField::DisplayName, reason)))
        .ok();
    if let Err(reason) = validate::new_password(acceptance.password.expose(), &found.email) {
        invalid.push((AcceptField::Password, reason));
    }
    let Some(display_name) = display_name.filter(|_| invalid.is_empty()) else {
        return Err(AcceptError::Invalid(invalid));
    };
    let password = acceptance.password;
    let hash = tokio::task::spawn_blocking(move || passwords.hash(password.expose()))
        .await
        .map_err(|_| AcceptError::Hashing)?
        .map_err(|_| AcceptError::Hashing)?;

    let scope = TenantScope::new(found.organization_id);
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    // Serializes with the team changes of the same organization.
    repo::organizations::lock(&mut tx).await?;
    let now = clock.now();
    if repo::users::email_taken(&mut tx, &found.email).await? {
        return Err(AcceptError::EmailTaken {
            organization_id: found.organization_id,
        });
    }
    if !repo::invitations::mark_accepted(&mut tx, found.id, acceptance.token.hash(), now).await? {
        return Err(AcceptError::InvalidToken);
    }
    let invitation = repo::invitations::get(&mut tx, found.id)
        .await?
        .ok_or(AcceptError::InvalidToken)?;
    let memberships = grantable_memberships(
        &mut tx,
        found.org_role,
        &invitation.memberships,
        license.allows(EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo)),
    )
    .await?;
    let user_id = UserId::new();
    repo::users::insert(
        &mut tx,
        &NewUser {
            id: user_id,
            email: &found.email,
            display_name: &display_name,
            password_hash: &hash,
            org_role: found.org_role,
            created_at: now,
        },
    )
    .await
    .map_err(|err| match err {
        InsertError::EmailTaken => AcceptError::EmailTaken {
            organization_id: found.organization_id,
        },
        InsertError::Database(err) => AcceptError::Database(err),
    })?;
    repo::memberships::replace_for_user(&mut tx, user_id, &memberships, now).await?;

    let token = SessionToken::generate();
    let (idle_expires_at, absolute_expires_at) = expiries(now, now, sessions);
    let session_id = SessionId::new();
    repo::sessions::create(
        &mut tx,
        &NewSession {
            id: session_id,
            user_id,
            token_hash: token.hash(),
            created_at: now,
            idle_expires_at,
            absolute_expires_at,
        },
    )
    .await?;
    tx.commit().await?;
    let principal = SessionPrincipal::new(scope, session_id, user_id, found.org_role);
    let staff_principal = Some(StaffPrincipal::new(&principal));
    Ok(AcceptedInvitation {
        invitation_id: found.id,
        token,
        principal,
        staff_principal,
        license,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REL-08: neither the acceptance nor the preview shows a name, an email, or a secret.
    #[test]
    fn debug_never_shows_personal_data_or_secrets() {
        let token = LinkToken::generate();
        let acceptance = Acceptance {
            token: token.clone(),
            display_name: "Ana Souza".to_owned(),
            password: Secret::new("a long password".to_owned()),
        };
        let preview = InvitationPreview {
            organization_name: "Acme".to_owned(),
            organization_slug: "acme".to_owned(),
            email: "ana@example.com".to_owned(),
        };
        for rendered in [format!("{acceptance:?}"), format!("{preview:?}")] {
            for secret in [
                "Ana Souza",
                "a long password",
                "ana@example.com",
                token.expose(),
            ] {
                assert!(!rendered.contains(secret), "{rendered}");
            }
        }
    }

    #[test]
    fn links_expire_seven_days_after_they_are_sent() {
        let sent: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        assert_eq!(expiry(sent), "2026-12-08T10:00:00Z".parse().unwrap());
    }
}
