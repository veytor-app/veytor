//! The confirmation session of a Fast Apply email link (career-site-and-fast-apply §§5.9, 7.6;
//! ADR 0014 A11): redeeming the link, and listing what the proven email may confirm. It reads no
//! candidate data and confirms nothing.

use jiff::{SignedDuration, Timestamp};
use sqlx::types::Json;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::ai::{Clock, clock};
use crate::auth::link_token::LinkToken;
use crate::auth::sessions::SessionToken;
use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::fast_apply::codes::CONFIRMABLE_FOR;
use crate::fast_apply::{DocumentContentKind, KnockoutAnswer, PendingConsent, SubmissionUpload};
use crate::ids::{ApplicationSubmissionId, JobId, OrganizationId};
use crate::repo::{from_micros, micros};
use crate::tenancy::SystemTx;

/// How long a confirmation session lasts.
pub const SESSION_LIFETIME: SignedDuration = SignedDuration::from_mins(30);

/// Which credential a submission route received.
#[derive(Debug)]
pub enum EmailProof {
    /// The confirmation session of an application's own link.
    Confirmation(SessionToken),
    /// A privacy portal session, which counts only when an email link opened it.
    Portal(SessionToken),
}

/// Why a redemption failed.
#[derive(Debug, thiserror::Error)]
pub enum RedeemError {
    /// Unknown, expired, used, or naming a submission that is gone.
    #[error("the confirmation link is not valid")]
    InvalidToken,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for RedeemError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

const FIND_LINK: &str = "SELECT application_submission_id FROM portal_links
WHERE token_sha256 = $1 AND kind = 'application_confirmation' AND used_at IS NULL
  AND expires_at > to_timestamp($2::float8 / 1000000)";

const LOCK_SUBMISSION: &str = "SELECT 1 FROM application_submissions WHERE id = $1 FOR UPDATE";

const USE_LINK: &str = "UPDATE portal_links SET used_at = to_timestamp($2::float8 / 1000000)
WHERE token_sha256 = $1 AND kind = 'application_confirmation' AND used_at IS NULL
  AND expires_at > to_timestamp($2::float8 / 1000000)
RETURNING organization_id, business_unit_id, application_submission_id, proof_key_digest,
    message_id";

const OPEN: &str = "INSERT INTO application_confirmation_sessions
    (id, organization_id, business_unit_id, application_submission_id, proof_kind,
     proof_key_digest, evidence_message_id, token_sha256, created_at, expires_at)
VALUES ($1, $2, $3, $4, 'email', $5, $6, $7, to_timestamp($8::float8 / 1000000),
    to_timestamp($9::float8 / 1000000))";

/// System scope: consumes the link of `token` and opens its confirmation session, atomically.
pub async fn redeem(
    pool: &PgPool,
    token: &LinkToken,
    clock: &dyn Clock,
) -> Result<SessionToken, RedeemError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let hash = token.hash();
    let submission: Uuid = sqlx::query_scalar(FIND_LINK)
        .bind(&hash[..])
        .bind(micros(clock.now()))
        .fetch_optional(tx.conn())
        .await?
        .ok_or(RedeemError::InvalidToken)?;
    // The submission before the link and the session (ADR 0014 A11).
    sqlx::query(LOCK_SUBMISSION)
        .bind(submission)
        .fetch_optional(tx.conn())
        .await?
        .ok_or(RedeemError::InvalidToken)?;
    let now = clock.now();
    let link = sqlx::query(USE_LINK)
        .bind(&hash[..])
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?
        .ok_or(RedeemError::InvalidToken)?;
    let session = SessionToken::generate();
    sqlx::query(OPEN)
        .bind(Uuid::new_v4())
        .bind(link.try_get::<Uuid, _>("organization_id")?)
        .bind(link.try_get::<Uuid, _>("business_unit_id")?)
        .bind(link.try_get::<Uuid, _>("application_submission_id")?)
        .bind(link.try_get::<Vec<u8>, _>("proof_key_digest")?)
        .bind(link.try_get::<String, _>("message_id")?)
        .bind(&session.hash()[..])
        .bind(micros(now))
        .bind(micros(clock::add(now, SESSION_LIFETIME.unsigned_abs())))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(session)
}

/// One submission the proven email may confirm. Candidate PII: no `Debug`.
pub struct Listed {
    pub id: ApplicationSubmissionId,
    pub reference: String,
    /// The job applied for, and its title; `None` for the talent pool.
    pub job: Option<(JobId, String)>,
    pub created_at: Timestamp,
    /// As the applicant typed it: plain text only.
    pub file_name: Option<String>,
    pub content_kind: DocumentContentKind,
    pub answers: Vec<KnockoutAnswer>,
    pub pending_consents: Vec<PendingConsent>,
}

pub struct Listing {
    /// Newest first.
    pub items: Vec<Listed>,
    /// The submission of the link that opened the session, when it is in `items`.
    pub linked: Option<ApplicationSubmissionId>,
}

/// One row per eligible submission, or one row without a submission for a live session that has
/// none. No row at all is a session that is not authorized.
macro_rules! list_sql {
    ($session:literal) => {
        concat!(
            "WITH session AS (",
            $session,
            ")
SELECT session.organization_id, session.proof_key_digest, session.linked, session.email,
       sub.id, sub.reference, sub.job_id, j.title,
       (extract(epoch FROM sub.created_at) * 1000000)::bigint AS created_at,
       sub.upload, sub.knockout_answers, sub.pending_consents
FROM session
LEFT JOIN application_submissions sub
  ON sub.organization_id = session.organization_id
 AND sub.business_unit_id = session.business_unit_id
 AND sub.contact_key_digest = session.proof_key_digest
 AND sub.contact_key_kind = 'email' AND sub.confirmed_at IS NULL
 AND sub.created_at > to_timestamp($3::float8 / 1000000)
LEFT JOIN jobs j
  ON j.organization_id = sub.organization_id AND j.business_unit_id = sub.business_unit_id
 AND j.id = sub.job_id
ORDER BY sub.created_at DESC, sub.id DESC"
        )
    };
}

const LIST_CONFIRMATION: &str = list_sql!(
    "SELECT s.organization_id, s.business_unit_id, s.proof_key_digest,
            s.application_submission_id AS linked, NULL::text AS email
     FROM application_confirmation_sessions s
     JOIN application_submissions l
       ON l.organization_id = s.organization_id AND l.business_unit_id = s.business_unit_id
      AND l.id = s.application_submission_id AND l.contact_key_digest = s.proof_key_digest
     WHERE s.token_sha256 = $1 AND s.revoked_at IS NULL
       AND s.expires_at > to_timestamp($2::float8 / 1000000)"
);

const LIST_PORTAL: &str = list_sql!(
    "SELECT s.organization_id, s.business_unit_id, s.proof_key_digest,
            NULL::uuid AS linked, c.email
     FROM portal_sessions s
     JOIN candidates c
       ON c.organization_id = s.organization_id AND c.business_unit_id = s.business_unit_id
      AND c.id = s.candidate_id AND c.anonymized_at IS NULL
     WHERE s.token_sha256 = $1 AND s.proof_kind = 'email'
       AND s.idle_expires_at > to_timestamp($2::float8 / 1000000)
       AND s.absolute_expires_at > to_timestamp($2::float8 / 1000000)"
);

/// The unconfirmed submissions of the proven email in the session's unit, read with the
/// session's own validity in one statement. `None` when the session is not authorized.
pub async fn list(
    pool: &PgPool,
    keys: &DigestKeys,
    proof: &EmailProof,
    now: Timestamp,
) -> Result<Option<Listing>, DbError> {
    let (sql, hash) = match proof {
        EmailProof::Confirmation(token) => (LIST_CONFIRMATION, token.hash()),
        EmailProof::Portal(token) => (LIST_PORTAL, token.hash()),
    };
    let oldest = now.checked_sub(CONFIRMABLE_FOR).unwrap_or(Timestamp::MIN);
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let rows = sqlx::query(sql)
        .bind(&hash[..])
        .bind(micros(now))
        .bind(micros(oldest))
        .fetch_all(tx.conn())
        .await?;
    tx.rollback().await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    if let EmailProof::Portal(_) = proof {
        // The candidate still holds the email the session proved (ADR 0010 section 6).
        let organization = OrganizationId::from_uuid(first.try_get("organization_id")?);
        let email: Option<String> = first.try_get("email")?;
        let proven: Vec<u8> = first.try_get("proof_key_digest")?;
        if !keys.proves_current_key(organization, ProofKind::Email, email.as_deref(), &proven) {
            return Ok(None);
        }
    }
    let session_link: Option<Uuid> = first.try_get("linked")?;
    let mut items = Vec::new();
    for row in &rows {
        let Some(id) = row.try_get::<Option<Uuid>, _>("id")? else {
            continue;
        };
        let Json(upload): Json<SubmissionUpload> = row.try_get("upload")?;
        let Json(answers): Json<Vec<KnockoutAnswer>> = row.try_get("knockout_answers")?;
        let Json(pending_consents): Json<Vec<PendingConsent>> = row.try_get("pending_consents")?;
        items.push(Listed {
            id: ApplicationSubmissionId::from_uuid(id),
            reference: row.try_get("reference")?,
            job: row
                .try_get::<Option<Uuid>, _>("job_id")?
                .map(JobId::from_uuid)
                .zip(row.try_get("title")?),
            created_at: from_micros(row.try_get("created_at")?),
            file_name: upload.file_name,
            content_kind: upload.content_kind,
            answers,
            pending_consents,
        });
    }
    let linked = session_link
        .map(ApplicationSubmissionId::from_uuid)
        .filter(|linked| items.iter().any(|item| item.id == *linked));
    Ok(Some(Listing { items, linked }))
}

/// The applicant sessions a sign-out ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SignedOut {
    /// The ID and candidate of the portal session that ended.
    pub portal: Option<(Uuid, Uuid)>,
    pub confirmation: bool,
}

const END_PORTAL: &str = "DELETE FROM portal_sessions WHERE token_sha256 = $1
RETURNING id, candidate_id";

const END_CONFIRMATION: &str = "UPDATE application_confirmation_sessions
SET revoked_at = to_timestamp($2::float8 / 1000000)
WHERE token_sha256 = $1 AND revoked_at IS NULL";

/// Applicant sign-out (ADR 0014 A11): ends every presented applicant session in one system
/// transaction, each found by its own token hash, portal first. It takes no submission or
/// candidate lock and returns no session or tenant data beyond the IDs to log.
pub async fn sign_out(
    pool: &PgPool,
    portal: Option<&SessionToken>,
    confirmation: Option<&SessionToken>,
    now: Timestamp,
) -> Result<SignedOut, DbError> {
    let mut ended = SignedOut::default();
    if portal.is_none() && confirmation.is_none() {
        return Ok(ended);
    }
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    if let Some(token) = portal {
        let row = sqlx::query(END_PORTAL)
            .bind(&token.hash()[..])
            .fetch_optional(tx.conn())
            .await?;
        ended.portal = row
            .map(|row| Ok::<_, sqlx::Error>((row.try_get("id")?, row.try_get("candidate_id")?)))
            .transpose()?;
    }
    if let Some(token) = confirmation {
        ended.confirmation = sqlx::query(END_CONFIRMATION)
            .bind(&token.hash()[..])
            .bind(micros(now))
            .execute(tx.conn())
            .await?
            .rows_affected()
            > 0;
    }
    tx.commit().await?;
    Ok(ended)
}
