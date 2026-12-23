//! Magic links (consent and privacy spec §7.3; ADR 0004 §6).
//!
//! - **Request.** [`request`] counts the (organization slug, email) pair whatever it names, then
//!   looks up every candidate with that email in that organization who is not anonymized
//!   ([`candidates_for_link`], system scope) and stores one link per candidate, each with the
//!   Message-ID of the email that will carry it. An unknown organization, an unknown or
//!   anonymized email, and a pair over its limit all end without a link; the caller answers every
//!   case the same way, after the response is sent.
//! - **A new candidate.** [`create_for_candidate`] stores the link of the privacy notice email in
//!   the transaction that creates the candidate.
//! - **Redeem.** [`redeem`] locks the candidate before the link. It checks the link's email
//!   binding and expiry, marks it used, opens a session, and writes `portal.signed_in`, all in
//!   one system-scope transaction.

use std::fmt;

use jiff::Timestamp;
use sqlx::{PgPool, Row};

use crate::ai::{Clock, clock};
use crate::auth::link_token::LinkToken;
use crate::auth::sessions::SessionToken;
use crate::auth::validate::{normalize_email, normalize_slug};
use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::country_packs::NoticeLocale;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId, PortalLinkId, PortalSessionId};
use crate::portal::throttle::PortalLinkThrottle;
use crate::portal::{
    LINK_VALIDITY, PortalPrincipal, SESSION_ABSOLUTE_TIMEOUT, SESSION_IDLE_TIMEOUT, new_message_id,
};
use crate::privacy::audit::{Actor, AuditEvent, LinkReason, NewAuditEntry, Subject, TraceId};
use crate::repo;
use crate::repo::portal::NewLink;
use crate::repo::{from_micros, micros};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// A candidate who gets a link: who they are to the controller, and where the email goes.
/// `Debug` never shows the email.
#[derive(Clone, PartialEq, Eq)]
pub struct LinkCandidate {
    pub organization_id: OrganizationId,
    pub organization_name: String,
    pub organization_slug: String,
    pub business_unit_id: BusinessUnitId,
    pub business_unit_name: String,
    pub candidate_id: CandidateId,
    /// Personal data: never log it.
    pub email: String,
    pub locale: NoticeLocale,
}

impl fmt::Debug for LinkCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkCandidate")
            .field("organization_id", &self.organization_id)
            .field("business_unit_id", &self.business_unit_id)
            .field("candidate_id", &self.candidate_id)
            .field("locale", &self.locale)
            .finish_non_exhaustive()
    }
}

/// A stored link and its token, ready to email. `Debug` never shows the token or the email.
#[derive(Debug)]
pub struct PreparedLink {
    pub link_id: PortalLinkId,
    pub token: LinkToken,
    /// The Message-ID the email must carry (stored on the link).
    pub message_id: String,
    pub expires_at: Timestamp,
    pub recipient: LinkCandidate,
}

/// What a link request led to. The caller answers every case the same way.
#[derive(Debug)]
pub enum LinkRequest {
    /// The (organization, email) pair has had its emails this hour: nothing is sent.
    OverLimit,
    /// One link per matching candidate; none for an unknown organization or email.
    Prepared(Vec<PreparedLink>),
}

const FIND: &str = "\
SELECT o.id AS organization_id, o.name AS organization_name, o.slug,
       b.id AS business_unit_id, b.name AS business_unit_name,
       c.id AS candidate_id, c.email, c.locale
FROM organizations o
JOIN candidates c ON c.organization_id = o.id AND c.email = $2 AND c.anonymized_at IS NULL
JOIN business_units b ON b.organization_id = c.organization_id AND b.id = c.business_unit_id
WHERE o.slug = $1
ORDER BY c.id";

/// System scope: every candidate who is not anonymized with `email` in the organization with
/// `slug`, in every business unit. Empty for an unknown organization or email. Both values are
/// normalized first.
pub async fn candidates_for_link(
    pool: &PgPool,
    slug: &str,
    email: &str,
) -> Result<Vec<LinkCandidate>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let rows = sqlx::query(FIND)
        .bind(normalize_slug(slug))
        .bind(normalize_email(email))
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    rows.into_iter()
        .map(|row| {
            let locale: String = row.try_get("locale")?;
            Ok(LinkCandidate {
                organization_id: OrganizationId::from_uuid(row.try_get("organization_id")?),
                organization_name: row.try_get("organization_name")?,
                organization_slug: row.try_get("slug")?,
                business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
                business_unit_name: row.try_get("business_unit_name")?,
                candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
                email: row.try_get("email")?,
                locale: NoticeLocale::parse(&locale).unwrap_or(NoticeLocale::EnUs),
            })
        })
        .collect()
}

/// A new link for one candidate, valid from `now` for 24 hours, with a Message-ID in
/// `message_domain`.
fn new_link(now: Timestamp, message_domain: &str) -> (LinkToken, NewLink) {
    let token = LinkToken::generate();
    let link = NewLink {
        id: PortalLinkId::new(),
        token_sha256: token.hash(),
        message_id: new_message_id(message_domain),
        created_at: now,
        expires_at: clock::add(now, LINK_VALIDITY),
    };
    (token, link)
}

/// Handles a link request for `slug` and `email` at `now`: counts the pair, then stores one link
/// per matching candidate. See [`LinkRequest`].
pub async fn request(
    pool: &PgPool,
    keys: &DigestKeys,
    slug: &str,
    email: &str,
    now: Timestamp,
    message_domain: &str,
) -> Result<LinkRequest, DbError> {
    let (slug, email) = (normalize_slug(slug), normalize_email(email));
    if !PortalLinkThrottle::new(pool.clone())
        .take_address(&slug, &email, now)
        .await?
    {
        return Ok(LinkRequest::OverLimit);
    }
    let candidates = candidates_for_link(pool, &slug, &email).await?;
    let Some(first) = candidates.first() else {
        return Ok(LinkRequest::Prepared(Vec::new()));
    };
    let mut tx = TenantTx::begin(pool, &TenantScope::new(first.organization_id)).await?;
    // Issuance waits for a candidate lock for a bounded time only; a timeout rolls back and no
    // link is stored. Nothing is sent from inside this transaction.
    if let Err(err) = super::bound_candidate_lock_wait(tx.conn(), pool).await {
        tx.rollback().await?;
        return Err(err);
    }
    let mut prepared = Vec::with_capacity(candidates.len());
    for recipient in candidates {
        let (token, link) = new_link(now, message_domain);
        let digest = keys.proof_key_digest(
            recipient.organization_id,
            ProofKind::Email,
            &recipient.email,
        );
        let inserted = repo::portal::insert_link(
            &mut tx,
            recipient.business_unit_id,
            recipient.candidate_id,
            &link,
            &recipient.email,
            &digest,
        )
        .await?;
        if !inserted {
            continue;
        }
        prepared.push(PreparedLink {
            link_id: link.id,
            token,
            message_id: link.message_id,
            expires_at: link.expires_at,
            recipient,
        });
    }
    tx.commit().await?;
    Ok(LinkRequest::Prepared(prepared))
}

/// A link stored for a new candidate, ready to email with the privacy notice.
#[derive(Debug)]
pub struct CandidateLink {
    pub link_id: PortalLinkId,
    pub token: LinkToken,
    pub message_id: String,
    pub expires_at: Timestamp,
}

/// Stores a link for one candidate of `unit` in the caller's transaction, such as the one that
/// creates the candidate, so the privacy notice email sent after the commit carries a link that
/// works. `email` is the address the link is sent to, which the candidate must still hold. A
/// candidate with no email gets no link: `Ok(None)`, because a magic link goes by email only and
/// the privacy path of a candidate without one is the phone code (ADR 0010 section 5).
pub async fn create_for_candidate(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: CandidateId,
    email: Option<&str>,
    now: Timestamp,
    message_domain: &str,
) -> Result<Option<CandidateLink>, DbError> {
    let Some(email) = email else {
        return Ok(None);
    };
    let (token, link) = new_link(now, message_domain);
    insert_candidate_link(tx, keys, unit, candidate, email, token, link)
        .await
        .map(Some)
}

/// Stores the link for a candidate notice with the attempt's stable Message-ID.
pub(crate) async fn create_notice_link(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: CandidateId,
    email: &str,
    now: Timestamp,
    message_id: String,
) -> Result<CandidateLink, DbError> {
    let token = LinkToken::generate();
    let link = NewLink {
        id: PortalLinkId::new(),
        token_sha256: token.hash(),
        message_id,
        created_at: now,
        expires_at: clock::add(now, LINK_VALIDITY),
    };
    insert_candidate_link(tx, keys, unit, candidate, email, token, link).await
}

async fn insert_candidate_link(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: CandidateId,
    email: &str,
    token: LinkToken,
    link: NewLink,
) -> Result<CandidateLink, DbError> {
    let digest = keys.proof_key_digest(tx.organization_id(), ProofKind::Email, email);
    if !repo::portal::insert_link(tx, unit, candidate, &link, email, &digest).await? {
        return Err(DbError::Query(
            "the candidate does not hold the link's email address".into(),
        ));
    }
    Ok(CandidateLink {
        link_id: link.id,
        token,
        message_id: link.message_id,
        expires_at: link.expires_at,
    })
}

/// Why a redemption failed. Carries IDs only, safe to log.
#[derive(Debug, thiserror::Error)]
pub enum RedeemError {
    /// The token is unknown, expired, used, or bound to a previous email address.
    #[error("the portal link is not valid")]
    InvalidToken,
    /// The link's candidate was anonymized. The link is used up.
    #[error("the candidate is anonymized")]
    CandidateAnonymized { candidate_id: CandidateId },
    /// The final commit failed, so the link may be spent although no session was delivered.
    /// The client requests a new link instead of retrying with this one.
    #[error("the redemption commit failed")]
    CommitFailed(#[source] DbError),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for RedeemError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err.into())
    }
}

/// A redeemed link: the new session's principal and its cookie token.
#[derive(Debug)]
pub struct Redeemed {
    pub principal: PortalPrincipal,
    pub token: SessionToken,
    pub link_id: PortalLinkId,
}

const LOCK_CANDIDATE: &str = "\
SELECT c.organization_id, c.business_unit_id, c.id AS candidate_id, c.anonymized_at IS NOT NULL AS anonymized,
       c.email, c.phone
FROM portal_links l
JOIN candidates c ON c.organization_id = l.organization_id
    AND c.business_unit_id = l.business_unit_id AND c.id = l.candidate_id
WHERE l.token_sha256 = $1
  AND l.used_at IS NULL AND l.expires_at > to_timestamp($2::float8 / 1000000)
FOR SHARE OF c";

const LOCK_LINK: &str = "\
SELECT id, message_id, proof_kind, proof_key_digest FROM portal_links
WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND token_sha256 = $4
  AND used_at IS NULL
FOR UPDATE";

const USE: &str = "\
UPDATE portal_links SET used_at = to_timestamp($5::float8 / 1000000)
WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4
  AND expires_at > to_timestamp($5::float8 / 1000000)";

const OPEN_SESSION: &str = "\
INSERT INTO portal_sessions (
    id, organization_id, business_unit_id, candidate_id, token_sha256, evidence_message_id,
    created_at, last_seen_at, idle_expires_at, absolute_expires_at, proof_kind, proof_key_digest
) VALUES ($1, $2, $3, $4, $5, $6, to_timestamp($7::float8 / 1000000),
    to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000),
    to_timestamp($9::float8 / 1000000), $10, $11)";

/// Whether the link still proves a key the candidate holds: the link's `proof_kind` and
/// `proof_key_digest` against the candidate row's current key of that kind.
fn binding_holds(
    keys: &DigestKeys,
    organization_id: OrganizationId,
    candidate: &sqlx::postgres::PgRow,
    link: &sqlx::postgres::PgRow,
) -> Result<bool, DbError> {
    let kind: String = link.try_get("proof_kind")?;
    let stored: Vec<u8> = link.try_get("proof_key_digest")?;
    let Some(kind) = ProofKind::parse(&kind) else {
        return Ok(false);
    };
    let current: Option<String> = candidate.try_get(kind.as_str())?;
    Ok(keys.proves_current_key(organization_id, kind, current.as_deref(), &stored))
}

/// The expiries of a portal session opened at `created_at` and last used at `now`.
pub(crate) fn expiries(created_at: Timestamp, now: Timestamp) -> (Timestamp, Timestamp) {
    let absolute = clock::add(created_at, SESSION_ABSOLUTE_TIMEOUT);
    let idle = clock::add(now, SESSION_IDLE_TIMEOUT).min(absolute);
    (idle, absolute)
}

/// System scope: redeems the link of `token` and opens a portal session for its candidate.
pub async fn redeem(
    pool: &PgPool,
    keys: &DigestKeys,
    token: &LinkToken,
    clock: &dyn Clock,
    trace_id: Option<TraceId>,
) -> Result<Redeemed, RedeemError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let role_lock_timeout = super::bound_candidate_lock_wait(tx.conn(), pool).await?;
    let token_sha256 = token.hash();
    let candidate = sqlx::query(LOCK_CANDIDATE)
        .bind(&token_sha256[..])
        .bind(micros(clock.now()))
        .fetch_optional(tx.conn())
        .await;
    let candidate = match candidate {
        Ok(Some(candidate)) => candidate,
        Ok(None) => {
            tx.rollback().await?;
            return Err(RedeemError::InvalidToken);
        }
        Err(err) => {
            tx.rollback().await?;
            return Err(err.into());
        }
    };
    let organization_id = OrganizationId::from_uuid(candidate.try_get("organization_id")?);
    let business_unit_id = BusinessUnitId::from_uuid(candidate.try_get("business_unit_id")?);
    let candidate_id = CandidateId::from_uuid(candidate.try_get("candidate_id")?);
    let anonymized: bool = candidate.try_get("anonymized")?;

    // Start a fresh statement after the candidate lock. A correction or erasure that held the
    // lock may have deleted the link while we waited.
    let link = sqlx::query(LOCK_LINK)
        .bind(organization_id.as_uuid())
        .bind(business_unit_id.as_uuid())
        .bind(candidate_id.as_uuid())
        .bind(&token_sha256[..])
        .fetch_optional(tx.conn())
        .await?
        .ok_or(RedeemError::InvalidToken)?;
    // The bound covers both locks of the redemption; the writes below wait as usual.
    super::set_lock_timeout(tx.conn(), &role_lock_timeout).await?;
    let now = clock.now();
    let link_id = PortalLinkId::from_uuid(link.try_get("id")?);
    let message_id: String = link.try_get("message_id")?;
    let proof_kind: String = link.try_get("proof_kind")?;
    let proof_key_digest: Vec<u8> = link.try_get("proof_key_digest")?;
    if !anonymized && !binding_holds(keys, organization_id, &candidate, &link)? {
        return Err(RedeemError::InvalidToken);
    }
    let used = sqlx::query(USE)
        .bind(organization_id.as_uuid())
        .bind(business_unit_id.as_uuid())
        .bind(candidate_id.as_uuid())
        .bind(link_id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?
        .rows_affected();
    if used == 0 {
        return Err(RedeemError::InvalidToken);
    }
    if anonymized {
        tx.commit().await.map_err(RedeemError::CommitFailed)?;
        return Err(RedeemError::CandidateAnonymized { candidate_id });
    }
    let session_token = SessionToken::generate();
    let session_id = PortalSessionId::new();
    let (idle, absolute) = expiries(now, now);
    sqlx::query(OPEN_SESSION)
        .bind(session_id.as_uuid())
        .bind(organization_id.as_uuid())
        .bind(business_unit_id.as_uuid())
        .bind(candidate_id.as_uuid())
        .bind(&session_token.hash()[..])
        .bind(&message_id)
        .bind(micros(now))
        .bind(micros(idle))
        .bind(micros(absolute))
        .bind(&proof_kind)
        .bind(&proof_key_digest)
        .execute(tx.conn())
        .await?;
    repo::audit_logs::insert(
        tx.conn(),
        organization_id,
        &NewAuditEntry {
            business_unit_id: Some(business_unit_id),
            actor: Actor::Candidate(candidate_id),
            subject: Subject::Candidate(candidate_id),
            event: AuditEvent::PortalSignedIn {
                portal_session_id: session_id,
                link_id,
            },
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    tx.commit().await.map_err(RedeemError::CommitFailed)?;
    Ok(Redeemed {
        principal: PortalPrincipal {
            scope: TenantScope::new(organization_id),
            keys: keys.clone(),
            session_id,
            business_unit_id,
            candidate_id,
            created_at: now,
            evidence_message_id: message_id,
            proof: crate::portal::ProofGrade::EmailLink,
        },
        token: session_token,
        link_id,
    })
}

/// Writes `portal.link_sent` for one link that was emailed, in the trail of the link's
/// organization: the candidate's ID and the link's, never the address.
#[allow(clippy::too_many_arguments)]
pub async fn record_sent(
    pool: &PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    candidate_id: CandidateId,
    link_id: PortalLinkId,
    reason: LinkReason,
    now: Timestamp,
    trace_id: Option<TraceId>,
) -> Result<(), DbError> {
    let mut tx = TenantTx::begin(pool, &TenantScope::new(organization_id)).await?;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(business_unit_id),
            actor: Actor::System,
            subject: Subject::Candidate(candidate_id),
            event: AuditEvent::PortalLinkSent { link_id, reason },
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// System scope: deletes every link that expired or was used before `now`.
pub async fn purge_expired(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    // An unsent confirmation email goes before its link.
    sqlx::query(
        "DELETE FROM confirmation_email_outbox o USING portal_links l
         WHERE o.portal_link_id = l.id
           AND (l.expires_at <= to_timestamp($1::float8 / 1000000) OR l.used_at IS NOT NULL)",
    )
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    let deleted = sqlx::query(
        "DELETE FROM portal_links
         WHERE expires_at <= to_timestamp($1::float8 / 1000000) OR used_at IS NOT NULL",
    )
    .bind(micros(now))
    .execute(tx.conn())
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(deleted)
}

/// Reads back a timestamp column written as microseconds. Kept here so the portal's system
/// queries share the repository convention.
pub(crate) fn timestamp(row: &sqlx::postgres::PgRow, column: &str) -> Result<Timestamp, DbError> {
    Ok(from_micros(row.try_get(column)?))
}
