//! The candidate privacy portal (consent and privacy spec §7.3, §7.4; ADR 0004 §6).
//!
//! A candidate is not a `users` row and never gets an `AuthContext`. They sign in with a magic
//! link emailed to the address on their record, which opens a portal session for exactly one
//! candidate. This module holds the named system-scope functions that run before the tenant is
//! known ([`links::candidates_for_link`], [`links::redeem`], [`sessions::authenticate`], and the
//! purges), and mints the [`TenantScope`] of a portal session as [`crate::auth::sessions`] does
//! for staff. Everything after runs in a [`crate::tenancy::TenantTx`] opened from that scope,
//! through functions that filter on the organization, the business unit, and the candidate.
//!
//! - [`links`]: requesting a link, the link of a new candidate, and redeeming a link.
//! - [`sessions`]: looking a session up by its cookie token, ending it, and the purge.
//! - [`throttle`]: the per-IP and per-(organization, email) link limits.
//! - [`applications`]: the candidate's applications and their evaluations.
//! - [`projection`]: what a session of each proof grade reads.
//! - [`consents`]: granting and withdrawing consent, and receipts.
//! - [`overview`]: what the portal shows the signed-in candidate.
//! - [`emails`]: the magic link and privacy notice emails, in the candidate's locale.

pub mod applications;
pub mod consents;
pub mod email_intents;
pub mod emails;
pub mod links;
pub mod overview;
pub mod projection;
pub mod sessions;
pub mod throttle;

use std::time::Duration;

use jiff::Timestamp;
use sqlx::PgPool;

use crate::ai::Clock;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;

use crate::ids::{BusinessUnitId, CandidateId, OrganizationId, PortalSessionId};
use crate::tenancy::{TenantScope, TenantTx};

/// How long a magic link works (decision P9).
pub const LINK_VALIDITY: Duration = Duration::from_secs(24 * 60 * 60);
/// A portal session ends this long after it was opened, however active (decision P9).
pub const SESSION_ABSOLUTE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// A portal session unused this long ends (decision P9).
pub const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The idle expiry is extended at most once per this interval, as for staff sessions.
pub const EXTEND_INTERVAL: Duration = Duration::from_secs(60);

/// The portal's path for an organization: `/privacy/{organization_slug}`.
pub fn portal_path(organization_slug: &str) -> String {
    format!("/privacy/{organization_slug}")
}

/// The path of the page that opens a magic link. The token goes in the fragment.
pub fn open_path(organization_slug: &str) -> String {
    format!("/privacy/{organization_slug}/open")
}

/// The page that redeems an application confirmation link. The token travels in the fragment.
pub fn confirm_path(organization_slug: &str) -> String {
    format!("/privacy/{organization_slug}/confirm")
}

/// The domain of the Message-IDs Veytor generates for portal emails: the host of
/// `PUBLIC_ORIGIN` (`https://ats.example.com:8443` gives `ats.example.com`).
pub fn message_domain(public_origin: &str) -> String {
    let host = public_origin
        .split_once("://")
        .map_or(public_origin, |(_, rest)| rest);
    let host = host.split(['/', ':']).next().unwrap_or_default();
    if !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        host.to_ascii_lowercase()
    } else {
        "veytor.invalid".to_owned()
    }
}

/// A new, unique Message-ID (without angle brackets) in `domain`.
pub fn new_message_id(domain: &str) -> String {
    format!("{}@{domain}", uuid::Uuid::new_v4().simple())
}

/// The candidate lock needed by a portal operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalAccess {
    /// Shares the candidate lock with other readers.
    Read,
    /// Takes the exclusive lock up front so writes never need to upgrade a shared lock.
    Write,
}

/// What proved the key that opened a portal session (ADR 0010 section 5, **A phone session is
/// limited, in three tiers**).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofGrade {
    /// An emailed single-use link: the full session.
    EmailLink,
    /// A one-time code sent to the candidate's phone, with its place in the order of issuance
    /// (`identity_challenges.issue_seq`).
    PhoneCode { issue_seq: i64 },
    /// A recovery code that staff sent to the checked candidate's phone.
    RecoveryCode { issue_seq: i64 },
}

impl ProofGrade {
    /// The grade stored on a session row, or `None` for a combination the schema forbids.
    pub(crate) fn from_row(method: &str, issue_seq: Option<i64>) -> Option<Self> {
        match (method, issue_seq) {
            ("email_link", None) => Some(Self::EmailLink),
            ("phone_code", Some(issue_seq)) => Some(Self::PhoneCode { issue_seq }),
            ("recovery_code", Some(issue_seq)) => Some(Self::RecoveryCode { issue_seq }),
            _ => None,
        }
    }

    /// The `issue_seq` of the phone proof, or `None` for a link.
    pub fn phone_issue_seq(self) -> Option<i64> {
        match self {
            Self::EmailLink => None,
            Self::PhoneCode { issue_seq } | Self::RecoveryCode { issue_seq } => Some(issue_seq),
        }
    }

    /// Whether a phone proof opened the session. Such a session never exports, erases, or reads
    /// the content of a request.
    pub fn is_phone(self) -> bool {
        self.phone_issue_seq().is_some()
    }
}

/// An authenticated portal session: the candidate it belongs to and the scope to open tenant
/// transactions with. Only this module creates one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalPrincipal {
    scope: TenantScope,
    /// Checks the session's binding to the key it proved (ADR 0010 section 6).
    keys: DigestKeys,
    pub session_id: PortalSessionId,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    /// When the session was opened (the recent sign-in rule of erasure reads it).
    pub created_at: Timestamp,
    /// The Message-ID of the link email that opened the session. Every consent the session
    /// writes stores it as evidence that the candidate controls the address.
    pub evidence_message_id: String,
    /// What proved the key that opened the session.
    pub proof: ProofGrade,
}

impl PortalPrincipal {
    /// The principal of a session that a proof other than an emailed link just opened.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn opened(
        keys: &DigestKeys,
        organization: OrganizationId,
        session_id: PortalSessionId,
        business_unit_id: BusinessUnitId,
        candidate_id: CandidateId,
        created_at: Timestamp,
        evidence_message_id: String,
        proof: ProofGrade,
    ) -> Self {
        Self {
            scope: TenantScope::new(organization),
            keys: keys.clone(),
            session_id,
            business_unit_id,
            candidate_id,
            created_at,
            evidence_message_id,
            proof,
        }
    }

    /// Opens a tenant transaction if this session is unexpired and proves the current email.
    /// The candidate stays locked until the operation commits or rolls back.
    pub async fn begin(
        &self,
        pool: &PgPool,
        access: PortalAccess,
        clock: &dyn Clock,
    ) -> Result<Option<TenantTx>, DbError> {
        let mut tx = TenantTx::begin_read_committed(pool, self.scope()).await?;
        let role_lock_timeout = bound_candidate_lock_wait(tx.conn(), pool).await?;
        let current = crate::repo::portal::session_is_current(&mut tx, self, access, clock).await;
        let current = match current {
            Ok(current) => current,
            Err(err) => {
                tx.rollback().await?;
                return Err(err);
            }
        };
        if !current {
            tx.rollback().await?;
            return Ok(None);
        }
        // The bound is for the candidate lock only: the operation's own writes wait as usual.
        set_lock_timeout(tx.conn(), &role_lock_timeout).await?;
        Ok(Some(tx))
    }

    pub(crate) fn keys(&self) -> &DigestKeys {
        &self.keys
    }

    /// The tenant scope of this session. Crate-private: a handler gets its transaction only from
    /// [`PortalPrincipal::begin`], which checks the session's binding under the candidate lock.
    pub(crate) fn scope(&self) -> &TenantScope {
        &self.scope
    }

    pub fn organization_id(&self) -> OrganizationId {
        self.scope.organization_id()
    }
}

/// The longest any one statement of a portal transaction may run.
const STATEMENT_BUDGET: &str = "5s";

/// Bounds how long the rest of the transaction on `conn` waits for a row lock, so a portal
/// request held up by a candidate write gives up with a lock-timeout error (a retryable
/// `503`) instead of holding its pool connection. Returns the setting it replaced. With one
/// connection there is no spare slot to keep for unrelated requests, so the bound is 1 ms.
pub(crate) async fn bound_candidate_lock_wait(
    conn: &mut sqlx::PgConnection,
    pool: &PgPool,
) -> Result<String, DbError> {
    let bound = if pool.options().get_max_connections() == 1 {
        "1ms"
    } else {
        "1s"
    };
    let previous: String = sqlx::query_scalar("SELECT current_setting('lock_timeout')")
        .fetch_one(&mut *conn)
        .await?;
    set_lock_timeout(conn, bound).await?;
    // The transaction budget: no statement of a portal transaction runs past it, so a stalled
    // statement cannot hold a pool connection or the candidate lock.
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(STATEMENT_BUDGET)
        .execute(conn)
        .await?;
    Ok(previous)
}

pub(crate) async fn set_lock_timeout(
    conn: &mut sqlx::PgConnection,
    value: &str,
) -> Result<(), DbError> {
    sqlx::query("SELECT set_config('lock_timeout', $1, true)")
        .bind(value)
        .execute(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_domain_is_the_public_origin_host() {
        assert_eq!(message_domain("https://ats.example.com"), "ats.example.com");
        assert_eq!(message_domain("http://localhost:3101"), "localhost");
        assert_eq!(
            message_domain("https://ATS.Example.com/"),
            "ats.example.com"
        );
        assert_eq!(message_domain("https://[::1]:80"), "veytor.invalid");
        let id = new_message_id("ats.example.com");
        assert!(crate::email::is_valid_message_id(&id), "{id}");
        assert!(id.ends_with("@ats.example.com"));
    }

    #[test]
    fn paths_name_the_organization() {
        assert_eq!(portal_path("acme"), "/privacy/acme");
        assert_eq!(open_path("acme"), "/privacy/acme/open");
    }
}
