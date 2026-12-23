//! Issuing a challenge (ADR 0010 section 5, **Tables**, **Limits** and **No enumeration**).
//!
//! A request that is inside the limits stores one `identity_challenges` row, for every number
//! whether or not a candidate holds it. A request that is not inside them (the issue bucket is
//! empty, or an enrollment holds the number lock) stores nothing and is answered with a token
//! that names no row, so the caller answers the same `202` in every case.

use argon2::password_hash::rand_core::{OsRng, RngCore};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::link_token::LinkToken;
use crate::candidates::identity::Digest;
use crate::country_packs::NoticeLocale;
use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::repo::{micros, number_locks};
use crate::tenancy::SystemTx;

/// A challenge or a selection lives 10 minutes.
pub const CHALLENGE_LIFETIME: SignedDuration = SignedDuration::from_mins(10);

/// The lane whose buckets and caps a request spends (ADR 0010 section 5, **Tables**).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BucketLane {
    /// Every anonymous request, for both purposes.
    Public,
    /// Staff-initiated recovery sends.
    Recovery,
    /// The privacy notices.
    Notice,
}

impl BucketLane {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Recovery => "recovery",
            Self::Notice => "notice",
        }
    }
}

/// What `issue_sign_in` did. Both variants carry a token, so the caller cannot tell them apart.
#[derive(Debug)]
pub enum Issued {
    /// A row was stored; the sending job is queued with `challenge_id`.
    Stored {
        challenge_id: Uuid,
        token: LinkToken,
    },
    /// Nothing was stored: the token names no row.
    Decoy { token: LinkToken },
}

impl Issued {
    pub fn token(&self) -> &LinkToken {
        match self {
            Self::Stored { token, .. } | Self::Decoy { token } => token,
        }
    }
}

/// A request for a `portal_sign_in` code.
#[derive(Debug, Clone, Copy)]
pub struct SignInRequest {
    pub organization: OrganizationId,
    pub digest: Digest,
    pub locale: NoticeLocale,
    pub now: Timestamp,
}

/// Takes one token of the issue bucket of (organization, digest, lane), settling both buckets of
/// the row to `now` first. `false` when the bucket is empty; the row is then unchanged, so a
/// refused request spends nothing. One statement, so parallel requests cannot pass the bucket.
pub(crate) async fn take_issue_token(
    conn: &mut PgConnection,
    organization: OrganizationId,
    digest: &Digest,
    lane: BucketLane,
    now: Timestamp,
) -> Result<bool, DbError> {
    const TAKE: &str = "INSERT INTO identity_phone_budget AS b
    (organization_id, phone_digest, lane, guess_tokens, issue_tokens, updated_at)
VALUES ($1, $2, $3, 10, 1, to_timestamp($4::float8 / 1000000))
ON CONFLICT (organization_id, phone_digest, lane) DO UPDATE SET
    guess_tokens = LEAST(10, b.guess_tokens
        + 10 * GREATEST(0, extract(epoch FROM EXCLUDED.updated_at - b.updated_at)) / 3600),
    issue_tokens = LEAST(2, b.issue_tokens
        + 3 * GREATEST(0, extract(epoch FROM EXCLUDED.updated_at - b.updated_at)) / 3600) - 1,
    updated_at = GREATEST(b.updated_at, EXCLUDED.updated_at)
WHERE LEAST(2, b.issue_tokens
        + 3 * GREATEST(0, extract(epoch FROM EXCLUDED.updated_at - b.updated_at)) / 3600) >= 1
RETURNING 1";
    let taken: Option<i32> = sqlx::query_scalar(TAKE)
        .bind(organization.as_uuid())
        .bind(digest.as_bytes())
        .bind(lane.as_str())
        .bind(micros(now))
        .fetch_optional(conn)
        .await?;
    Ok(taken.is_some())
}

/// Stores a `portal_sign_in` challenge for the number, when the request is inside the limits.
///
/// The transaction runs at `READ COMMITTED`. It takes the number lock shared without waiting: an
/// enrollment that holds or awaits it makes this a decoy, so the request never waits and its time
/// says nothing about the number. The attempt comes before the budget row, so a decoy spends no
/// bucket.
pub async fn issue_sign_in(pool: &sqlx::PgPool, request: SignInRequest) -> Result<Issued, DbError> {
    let token = LinkToken::generate();
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    if !admit(
        tx.conn(),
        request.organization,
        &request.digest,
        request.now,
    )
    .await?
    {
        tx.rollback().await?;
        return Ok(Issued::Decoy { token });
    }
    let challenge = NewChallenge {
        organization: request.organization,
        digest: &request.digest,
        submission_id: None,
        token: &token,
        locale: request.locale,
        now: request.now,
    };
    let id = insert(tx.conn(), &challenge).await?;
    tx.commit().await?;
    Ok(Issued::Stored {
        challenge_id: id,
        token,
    })
}

/// A request for a `submission_confirm` code (career site spec §7.6).
pub(crate) struct SubmissionCode<'a> {
    pub organization: OrganizationId,
    /// The digest of the submitted number.
    pub digest: &'a Digest,
    pub submission_id: Uuid,
    pub token: &'a LinkToken,
    pub locale: NoticeLocale,
    pub now: Timestamp,
}

/// Stores a challenge for the submission and retires its earlier ones, when the request is inside
/// the limits; otherwise changes nothing and returns `None`. The caller's transaction holds the
/// submission row, which it takes before any challenge row.
pub(crate) async fn issue_submission_confirm(
    conn: &mut PgConnection,
    request: &SubmissionCode<'_>,
) -> Result<Option<Uuid>, DbError> {
    // A guess locks its challenge and then the number's budget row, so the challenges this one
    // may retire are locked before the budget row too (ADR 0014 A2).
    sqlx::query(
        "SELECT id FROM identity_challenges
         WHERE organization_id = $1 AND submission_id = $2 AND used_at IS NULL
         ORDER BY id FOR UPDATE",
    )
    .bind(request.organization.as_uuid())
    .bind(request.submission_id)
    .execute(&mut *conn)
    .await?;
    if !admit(conn, request.organization, request.digest, request.now).await? {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE identity_challenges SET used_at = to_timestamp($3::float8 / 1000000)
         WHERE organization_id = $1 AND submission_id = $2 AND used_at IS NULL",
    )
    .bind(request.organization.as_uuid())
    .bind(request.submission_id)
    .bind(micros(request.now))
    .execute(&mut *conn)
    .await?;
    let challenge = NewChallenge {
        organization: request.organization,
        digest: request.digest,
        submission_id: Some(request.submission_id),
        token: request.token,
        locale: request.locale,
        now: request.now,
    };
    insert(conn, &challenge).await.map(Some)
}

/// The number lock, shared and without waiting, then one token of the issue bucket.
async fn admit(
    conn: &mut PgConnection,
    organization: OrganizationId,
    digest: &Digest,
    now: Timestamp,
) -> Result<bool, DbError> {
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1)")
        .bind(number_locks::key_of(digest))
        .fetch_one(&mut *conn)
        .await?;
    Ok(locked && take_issue_token(conn, organization, digest, BucketLane::Public, now).await?)
}

struct NewChallenge<'a> {
    organization: OrganizationId,
    digest: &'a Digest,
    submission_id: Option<Uuid>,
    token: &'a LinkToken,
    locale: NoticeLocale,
    now: Timestamp,
}

async fn insert(conn: &mut PgConnection, challenge: &NewChallenge<'_>) -> Result<Uuid, DbError> {
    let id = Uuid::new_v4();
    let mut nonce = [0u8; 16];
    OsRng.fill_bytes(&mut nonce);
    let expires = challenge
        .now
        .checked_add(CHALLENGE_LIFETIME)
        .unwrap_or(Timestamp::MAX);
    let purpose = if challenge.submission_id.is_some() {
        "submission_confirm"
    } else {
        "portal_sign_in"
    };
    sqlx::query(
        "INSERT INTO identity_challenges
    (id, organization_id, purpose, phone_digest, submission_id, token_sha256, code_nonce, locale,
     created_at, expires_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8,
        to_timestamp($9::float8 / 1000000), to_timestamp($10::float8 / 1000000))",
    )
    .bind(id)
    .bind(challenge.organization.as_uuid())
    .bind(purpose)
    .bind(challenge.digest.as_bytes())
    .bind(challenge.submission_id)
    .bind(&challenge.token.hash()[..])
    .bind(&nonce[..])
    .bind(challenge.locale.as_str())
    .bind(micros(challenge.now))
    .bind(micros(expires))
    .execute(conn)
    .await?;
    Ok(id)
}

/// The organization whose slug is `slug` (normalized by the caller), if any. A system-scope read
/// of the public portal address; it says nothing about any candidate.
pub async fn organization_by_slug(
    pool: &sqlx::PgPool,
    slug: &str,
) -> Result<Option<OrganizationId>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let id: Option<Uuid> = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = $1")
        .bind(slug)
        .fetch_optional(tx.conn())
        .await?;
    tx.rollback().await?;
    Ok(id.map(OrganizationId::from_uuid))
}
