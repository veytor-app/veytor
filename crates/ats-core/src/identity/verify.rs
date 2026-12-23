//! Verification of a one-time code (ADR 0010 section 5, **Verification**).
//!
//! Two short transactions. [`prove`] reads and writes only the challenge row and the budget row:
//! the attempt counter, the guess bucket and one constant-time compare, the same work for every
//! number and every token. It never reads or locks a candidate. [`finalize`] runs only after a
//! correct code, takes the candidate rows first, then the challenge, reads the clock after both
//! locks and consumes the challenge. Every refusal is the same [`Verified::Invalid`].

use argon2::password_hash::rand_core::{OsRng, RngCore};
use jiff::Timestamp;
use sqlx::Row;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::ai::Clock;
use crate::auth::link_token::LinkToken;
use crate::auth::sessions::SessionToken;
use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId, PortalSessionId};
use crate::portal::links::expiries;
use crate::portal::{PortalPrincipal, ProofGrade, bound_candidate_lock_wait, set_lock_timeout};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo;
use crate::repo::micros;
use crate::tenancy::SystemTx;

/// How long a selection token lives.
const SELECTION_LIFETIME: jiff::SignedDuration = jiff::SignedDuration::from_mins(10);

/// A portal session that a code opened.
#[derive(Debug)]
pub struct Opened {
    pub principal: PortalPrincipal,
    pub token: SessionToken,
}

/// One unit that holds the number, with the single-use token that signs in to its record.
#[derive(Debug)]
pub struct UnitChoice {
    pub business_unit_name: String,
    pub token: LinkToken,
}

/// What a code opened.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Verified {
    /// The same answer for a wrong code and for an expired, used, exhausted, revoked, throttled,
    /// unauthorized or unknown challenge.
    Invalid,
    Session(Opened),
    /// The number is held in several units: pick one with [`select`].
    Select(Vec<UnitChoice>),
}

/// A code is six digits. The compare always runs over six bytes so its time does not depend on
/// what was submitted; a value of another shape never matches.
fn code_matches(expected: &str, submitted: &str) -> bool {
    let mut padded = [b'x'; 6];
    for (slot, byte) in padded.iter_mut().zip(submitted.bytes()) {
        *slot = byte;
    }
    let shaped = submitted.len() == 6 && submitted.bytes().all(|b| b.is_ascii_digit());
    let equal: bool = expected.as_bytes().ct_eq(&padded).into();
    equal && shaped
}

/// A fixed value to compare against when the token names no row.
const DUMMY_CODE: &str = "000000";

/// Takes one guess token of the (organization, digest, lane) bucket, settling both buckets to
/// `now` first. `false` when it is empty; the row is then unchanged.
async fn take_guess_token(
    tx: &mut SystemTx,
    organization: Uuid,
    digest: &[u8],
    lane: &str,
    now: Timestamp,
) -> Result<bool, DbError> {
    const TAKE: &str = "INSERT INTO identity_phone_budget AS b
    (organization_id, phone_digest, lane, guess_tokens, issue_tokens, updated_at)
VALUES ($1, $2, $3, 9, 2, to_timestamp($4::float8 / 1000000))
ON CONFLICT (organization_id, phone_digest, lane) DO UPDATE SET
    guess_tokens = LEAST(10, b.guess_tokens
        + 10 * GREATEST(0, extract(epoch FROM EXCLUDED.updated_at - b.updated_at)) / 3600) - 1,
    issue_tokens = LEAST(2, b.issue_tokens
        + 3 * GREATEST(0, extract(epoch FROM EXCLUDED.updated_at - b.updated_at)) / 3600),
    updated_at = GREATEST(b.updated_at, EXCLUDED.updated_at)
WHERE LEAST(10, b.guess_tokens
        + 10 * GREATEST(0, extract(epoch FROM EXCLUDED.updated_at - b.updated_at)) / 3600) >= 1
RETURNING 1";
    let taken: Option<i32> = sqlx::query_scalar(TAKE)
        .bind(organization)
        .bind(digest)
        .bind(lane)
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    Ok(taken.is_some())
}

/// Step 1: the proof. Returns the challenge ID of a correct code (its `verified_at` is set), and
/// `None` for everything else. `recovery` selects the challenges of a recovery handle instead of
/// the others (the two endpoints never see each other's tokens).
pub async fn prove(
    pool: &sqlx::PgPool,
    keys: &DigestKeys,
    token: &LinkToken,
    code: &str,
    recovery: bool,
    clock: &dyn Clock,
) -> Result<Option<Uuid>, DbError> {
    let now = clock.now();
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    // A recovery handle that names no live challenge charges nothing (**Recovery lane**): the
    // lookup is one plain read, then the attempt is charged only for a live row.
    // The row is locked first and updated once: a second update of a row in one transaction
    // rechecks its foreign key to the submission, which a replacement code holds while it waits
    // for this row.
    let attempted = sqlx::query(
        "SELECT id, organization_id, phone_digest, code_nonce, purpose FROM identity_challenges
         WHERE token_sha256 = $1 AND (purpose = 'recovery') = $2
           AND used_at IS NULL AND expires_at > to_timestamp($3::float8 / 1000000)
           AND attempts < 5
         FOR NO KEY UPDATE",
    )
    .bind(&token.hash()[..])
    .bind(recovery)
    .bind(micros(now))
    .fetch_optional(tx.conn())
    .await?;
    let Some(row) = attempted else {
        // The work of a live row: one compare, here against a fixed value.
        let _ = code_matches(DUMMY_CODE, code);
        tx.rollback().await?;
        return Ok(None);
    };
    let id: Uuid = row.get("id");
    let organization: Uuid = row.get("organization_id");
    let digest: Vec<u8> = row.get("phone_digest");
    let nonce: Vec<u8> = row.get("code_nonce");
    let purpose: String = row.get("purpose");
    let lane = if purpose == "recovery" {
        "recovery"
    } else {
        "public"
    };
    let allowed = take_guess_token(&mut tx, organization, &digest, lane, now).await?;
    let expected = keys.challenge_code(OrganizationId::from_uuid(organization), id, &nonce);
    let matched = code_matches(&expected, code) && allowed;
    sqlx::query(
        "UPDATE identity_challenges SET attempts = attempts + 1,
             verified_at = COALESCE(verified_at,
                 CASE WHEN $3 THEN to_timestamp($2::float8 / 1000000) END)
         WHERE id = $1",
    )
    .bind(id)
    .bind(micros(now))
    .bind(matched)
    .execute(tx.conn())
    .await?;
    // A wrong code commits its attempt; the counter and the bucket are the limit.
    tx.commit().await?;
    Ok(matched.then_some(id))
}

/// A fresh evidence ID: 16 random bytes in hex at the reserved domain, holding no personal data.
pub(crate) fn new_evidence_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}@code.veytor.invalid")
}

/// The candidate a code may open, as read under its lock.
struct Holder {
    unit: BusinessUnitId,
    candidate: CandidateId,
    phone: String,
}

/// Opens the session of one candidate: mints its evidence ID and link, stores the session with the
/// proof it came from and records the sign-in. The candidate is locked by the caller.
#[allow(clippy::too_many_arguments)]
async fn open_session(
    tx: &mut SystemTx,
    keys: &DigestKeys,
    organization: OrganizationId,
    holder: &Holder,
    challenge: Uuid,
    issue_seq: i64,
    method: &'static str,
    now: Timestamp,
) -> Result<Opened, DbError> {
    let evidence = new_evidence_id();
    sqlx::query(
        "INSERT INTO identity_evidence_links
            (evidence_id, organization_id, business_unit_id, candidate_id, challenge_id)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&evidence)
    .bind(organization.as_uuid())
    .bind(holder.unit.as_uuid())
    .bind(holder.candidate.as_uuid())
    .bind(challenge)
    .execute(tx.conn())
    .await?;
    let session_token = SessionToken::generate();
    let session_id = PortalSessionId::new();
    let (idle, absolute) = expiries(now, now);
    let proof = keys.proof_key_digest(organization, ProofKind::Phone, &holder.phone);
    sqlx::query(
        "INSERT INTO portal_sessions (
            id, organization_id, business_unit_id, candidate_id, token_sha256,
            evidence_message_id, created_at, last_seen_at, idle_expires_at, absolute_expires_at,
            proof_kind, proof_key_digest, proof_method, proof_issue_seq
         ) VALUES ($1, $2, $3, $4, $5, $6, to_timestamp($7::float8 / 1000000),
            to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000),
            to_timestamp($9::float8 / 1000000), 'phone', $10, $12, $11)",
    )
    .bind(session_id.as_uuid())
    .bind(organization.as_uuid())
    .bind(holder.unit.as_uuid())
    .bind(holder.candidate.as_uuid())
    .bind(&session_token.hash()[..])
    .bind(&evidence)
    .bind(micros(now))
    .bind(micros(idle))
    .bind(micros(absolute))
    .bind(proof.as_bytes())
    .bind(issue_seq)
    .bind(method)
    .execute(tx.conn())
    .await?;
    // An enrolled phone refreshes the date its lapse is counted from, and nothing else. A phone
    // that already lapsed is not refreshed: it needs a new staff check.
    sqlx::query(
        "UPDATE candidates SET phone_enrolled_at = to_timestamp($4::float8 / 1000000)
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND phone_enrolled_at IS NOT NULL
           AND phone_enrolled_at + interval '12 months' > to_timestamp($4::float8 / 1000000)",
    )
    .bind(organization.as_uuid())
    .bind(holder.unit.as_uuid())
    .bind(holder.candidate.as_uuid())
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    repo::audit_logs::insert(
        tx.conn(),
        organization,
        &NewAuditEntry {
            business_unit_id: Some(holder.unit),
            actor: Actor::Candidate(holder.candidate),
            subject: Subject::Candidate(holder.candidate),
            event: AuditEvent::PortalSignedInByCode {
                portal_session_id: session_id,
                method,
            },
            trace_id: None,
            occurred_at: now,
        },
    )
    .await?;
    Ok(Opened {
        principal: PortalPrincipal::opened(
            keys,
            organization,
            session_id,
            holder.unit,
            holder.candidate,
            now,
            evidence,
            if method == "recovery_code" {
                ProofGrade::RecoveryCode { issue_seq }
            } else {
                ProofGrade::PhoneCode { issue_seq }
            },
        ),
        token: session_token,
    })
}

/// Step 2: the finalization of a `portal_sign_in` code that [`prove`] accepted.
///
/// The candidates that held the number when the code was sent (and still hold it at the same
/// revision) are locked first, in ascending ID order; then the challenge; the clock is read after
/// both. The challenge is consumed, and a session or the selections are created, only when the
/// delivery was durably authorized.
pub async fn finalize(
    pool: &sqlx::PgPool,
    keys: &DigestKeys,
    challenge_id: Uuid,
    clock: &dyn Clock,
) -> Result<Verified, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let role_lock_timeout = bound_candidate_lock_wait(tx.conn(), pool).await?;
    let Some(challenge) = sqlx::query(
        "SELECT organization_id, phone_digest, purpose FROM identity_challenges WHERE id = $1",
    )
    .bind(challenge_id)
    .fetch_optional(tx.conn())
    .await?
    else {
        tx.rollback().await?;
        return Ok(Verified::Invalid);
    };
    let organization: Uuid = challenge.get("organization_id");
    let digest: Vec<u8> = challenge.get("phone_digest");
    let purpose: String = challenge.get("purpose");
    if purpose != "portal_sign_in" && purpose != "recovery" {
        tx.rollback().await?;
        return Ok(Verified::Invalid);
    }
    let holders = sqlx::query(
        "SELECT c.id, c.business_unit_id, c.phone, b.name AS unit_name
         FROM candidates c
         JOIN identity_delivery_holders h ON h.candidate_id = c.id AND h.challenge_id = $3
           AND h.phone_revision = c.phone_revision
         JOIN business_units b ON b.organization_id = c.organization_id AND b.id = c.business_unit_id
         WHERE c.organization_id = $1 AND c.phone_digest = $2 AND c.anonymized_at IS NULL
         ORDER BY c.id FOR UPDATE OF c",
    )
    .bind(organization)
    .bind(&digest[..])
    .bind(challenge_id)
    .fetch_all(tx.conn())
    .await?;
    let locked = sqlx::query("SELECT issue_seq FROM identity_challenges WHERE id = $1 FOR UPDATE")
        .bind(challenge_id)
        .fetch_one(tx.conn())
        .await?;
    set_lock_timeout(tx.conn(), &role_lock_timeout).await?;
    let issue_seq: i64 = locked.get("issue_seq");
    // The clock is read after every lock is held: a wait behind a lock cannot extend the code.
    let now = clock.now();
    let consumed = sqlx::query(
        "UPDATE identity_challenges SET used_at = to_timestamp($2::float8 / 1000000)
         WHERE id = $1 AND verified_at IS NOT NULL AND used_at IS NULL
           AND expires_at > to_timestamp($2::float8 / 1000000)
         RETURNING EXISTS (SELECT 1 FROM identity_deliveries
                           WHERE challenge_id = $1 AND delivery IN ('claimed', 'sent', 'ambiguous')
                             AND dispatched_attempt = send_attempts) AS authorized",
    )
    .bind(challenge_id)
    .bind(micros(now))
    .fetch_optional(tx.conn())
    .await?;
    let authorized = match consumed {
        Some(row) => row.get::<bool, _>("authorized"),
        // Expired while waiting, or already used: nothing is consumed and nothing is created.
        None => {
            tx.rollback().await?;
            return Ok(Verified::Invalid);
        }
    };
    let org = OrganizationId::from_uuid(organization);
    if authorized && purpose == "recovery" && !holders.is_empty() {
        // The newest delivered code is the only live one: an earlier open recovery code of the
        // candidate dies with this redemption, whatever the state of the outcome write.
        sqlx::query(
            "UPDATE identity_challenges o
             SET used_at = to_timestamp($3::float8 / 1000000)
             FROM identity_challenges n
             WHERE n.id = $1 AND o.id <> n.id AND o.organization_id = $2
               AND o.purpose = 'recovery' AND o.candidate_id = n.candidate_id
               AND o.used_at IS NULL AND o.issue_seq < n.issue_seq",
        )
        .bind(challenge_id)
        .bind(organization)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    }
    let outcome = if !authorized || holders.is_empty() {
        // The challenge is used (committed below); no session, selection or grant.
        Verified::Invalid
    } else if holders.len() == 1 {
        let row = &holders[0];
        let holder = Holder {
            unit: BusinessUnitId::from_uuid(row.get("business_unit_id")),
            candidate: CandidateId::from_uuid(row.get("id")),
            phone: row.get::<Option<String>, _>("phone").unwrap_or_default(),
        };
        if holder.phone.is_empty() {
            Verified::Invalid
        } else {
            Verified::Session(
                open_session(
                    &mut tx,
                    keys,
                    org,
                    &holder,
                    challenge_id,
                    issue_seq,
                    if purpose == "recovery" {
                        "recovery_code"
                    } else {
                        "phone_code"
                    },
                    now,
                )
                .await?,
            )
        }
    } else {
        let expires = now
            .checked_add(SELECTION_LIFETIME)
            .unwrap_or(Timestamp::MAX);
        let mut choices = Vec::with_capacity(holders.len());
        for row in &holders {
            let token = LinkToken::generate();
            sqlx::query(
                "INSERT INTO identity_selections
                    (id, organization_id, challenge_id, business_unit_id, candidate_id,
                     phone_digest, token_sha256, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::float8 / 1000000))",
            )
            .bind(Uuid::new_v4())
            .bind(organization)
            .bind(challenge_id)
            .bind(row.get::<Uuid, _>("business_unit_id"))
            .bind(row.get::<Uuid, _>("id"))
            .bind(&digest[..])
            .bind(&token.hash()[..])
            .bind(micros(expires))
            .execute(tx.conn())
            .await?;
            choices.push(UnitChoice {
                business_unit_name: row.get("unit_name"),
                token,
            });
        }
        Verified::Select(choices)
    };
    tx.commit().await?;
    Ok(outcome)
}

/// Redeems one selection token: locks that candidate first, then the selection, reads the clock
/// after both, consumes the selection and opens the candidate's session.
pub async fn select(
    pool: &sqlx::PgPool,
    keys: &DigestKeys,
    token: &LinkToken,
    clock: &dyn Clock,
) -> Result<Verified, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let role_lock_timeout = bound_candidate_lock_wait(tx.conn(), pool).await?;
    let hash = token.hash();
    let Some(found) = sqlx::query(
        "SELECT organization_id, business_unit_id, candidate_id, challenge_id, phone_digest
         FROM identity_selections WHERE token_sha256 = $1",
    )
    .bind(&hash[..])
    .fetch_optional(tx.conn())
    .await?
    else {
        tx.rollback().await?;
        return Ok(Verified::Invalid);
    };
    let organization: Uuid = found.get("organization_id");
    let unit: Uuid = found.get("business_unit_id");
    let candidate_id: Uuid = found.get("candidate_id");
    let challenge_id: Uuid = found.get("challenge_id");
    let digest: Vec<u8> = found.get("phone_digest");
    let candidate = sqlx::query(
        "SELECT phone, phone_digest, anonymized_at IS NOT NULL AS anonymized FROM candidates
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(organization)
    .bind(unit)
    .bind(candidate_id)
    .fetch_optional(tx.conn())
    .await?;
    let selection = sqlx::query(
        "SELECT c.issue_seq FROM identity_selections s
         JOIN identity_challenges c ON c.id = s.challenge_id
         WHERE s.token_sha256 = $1 FOR UPDATE OF s",
    )
    .bind(&hash[..])
    .fetch_optional(tx.conn())
    .await?;
    set_lock_timeout(tx.conn(), &role_lock_timeout).await?;
    let now = clock.now();
    let (Some(candidate), Some(selection)) = (candidate, selection) else {
        tx.rollback().await?;
        return Ok(Verified::Invalid);
    };
    let consumed = sqlx::query(
        "UPDATE identity_selections SET used_at = to_timestamp($2::float8 / 1000000)
         WHERE token_sha256 = $1 AND used_at IS NULL
           AND expires_at > to_timestamp($2::float8 / 1000000)",
    )
    .bind(&hash[..])
    .bind(micros(now))
    .execute(tx.conn())
    .await?
    .rows_affected();
    let phone: Option<String> = candidate.get("phone");
    let holds = candidate
        .get::<Option<Vec<u8>>, _>("phone_digest")
        .is_some_and(|current| current == digest);
    if consumed == 0 || candidate.get::<bool, _>("anonymized") || !holds {
        tx.commit().await?;
        return Ok(Verified::Invalid);
    }
    let holder = Holder {
        unit: BusinessUnitId::from_uuid(unit),
        candidate: CandidateId::from_uuid(candidate_id),
        phone: phone.unwrap_or_default(),
    };
    let opened = open_session(
        &mut tx,
        keys,
        OrganizationId::from_uuid(organization),
        &holder,
        challenge_id,
        selection.get("issue_seq"),
        "phone_code",
        now,
    )
    .await?;
    tx.commit().await?;
    Ok(Verified::Session(opened))
}

/// Both steps of `POST /v1/portal/codes/verify`.
pub async fn verify(
    pool: &sqlx::PgPool,
    keys: &DigestKeys,
    token: &LinkToken,
    code: &str,
    clock: &dyn Clock,
) -> Result<Verified, DbError> {
    match prove(pool, keys, token, code, false, clock).await? {
        Some(id) => finalize(pool, keys, id, clock).await,
        None => Ok(Verified::Invalid),
    }
}

/// Both steps of `POST /v1/portal/codes/recover`. A handle that names no live recovery challenge
/// charges nothing and answers like a wrong code.
pub async fn recover(
    pool: &sqlx::PgPool,
    keys: &DigestKeys,
    handle: &LinkToken,
    code: &str,
    clock: &dyn Clock,
) -> Result<Verified, DbError> {
    match prove(pool, keys, handle, code, true, clock).await? {
        Some(id) => finalize(pool, keys, id, clock).await,
        None => Ok(Verified::Invalid),
    }
}
