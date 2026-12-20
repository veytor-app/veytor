//! The delivery claim of a challenge (ADR 0010 section 5, **Delivery claim**): an exclusive claim
//! and both reservations commit before the provider is called, and the call is authorized by a
//! durable per-attempt record written after the last check.
//!
//! The functions never lock a row of `identity_challenges` or `identity_phone_budget`, and the
//! public verification never reads `identity_deliveries`, so a delivery in progress delays no
//! failed verification and is delayed by none.

use std::fmt;

use jiff::{SignedDuration, Timestamp};
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::email::BoxFuture;
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::repo::micros;
use crate::tenancy::SystemTx;

/// The default daily ceiling of billable sends of an organization.
pub const DEFAULT_DAILY_CEILING: i64 = 200;
/// A claim that nobody resolved after this long is `ambiguous`.
pub const STALE_CLAIM: SignedDuration = SignedDuration::from_mins(2);
/// Attempts of one challenge: a definitive `NotSent` retries up to this many in all.
pub const MAX_ATTEMPTS: i16 = 3;

/// The lane of the organization's daily send ceiling that a challenge spends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaLane {
    Public,
    Confirm,
    Notice,
    Recovery,
}

impl QuotaLane {
    fn counter(self) -> &'static str {
        match self {
            Self::Public => "public_sent",
            Self::Confirm => "confirm_sent",
            Self::Notice => "notice_sent",
            Self::Recovery => "recovery_sent",
        }
    }

    /// The name stored in `identity_deliveries.reserved_lane`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Confirm => "confirm",
            Self::Notice => "notice",
            Self::Recovery => "recovery",
        }
    }

    fn of_purpose(purpose: &str) -> Option<Self> {
        match purpose {
            "portal_sign_in" => Some(Self::Public),
            "submission_confirm" => Some(Self::Confirm),
            "recovery" => Some(Self::Recovery),
            _ => None,
        }
    }

    /// The lane whose per-number rows (the buckets and the day's cap) the sends of this lane
    /// share: a confirmation spends the number's `public` cap.
    fn number_lane(self) -> &'static str {
        match self {
            Self::Public | Self::Confirm => "public",
            Self::Notice => "notice",
            Self::Recovery => "recovery",
        }
    }

    /// Billable sends of one number per UTC day in this lane.
    fn number_cap(self) -> i16 {
        match self {
            Self::Public | Self::Confirm => 6,
            Self::Notice => 2,
            Self::Recovery => 3,
        }
    }
}

/// What each lane may send on one UTC day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowances {
    pub public: i64,
    pub confirm: i64,
    pub notice: i64,
    pub recovery: i64,
}

impl Allowances {
    /// Splits `ceiling`: a reserve of 10% (at least 10) for `recovery` and nothing else,
    /// confirmations and notices at most a quarter each, and the rest for sign-in. A staff raise
    /// of today's ceiling adds to `recovery` only.
    pub fn of(ceiling: i64, raise: i64) -> Self {
        let reserve = ((ceiling + 9) / 10).max(10);
        let quarter = ceiling / 4;
        Self {
            public: (ceiling - reserve - 2 * quarter).max(0),
            confirm: quarter,
            notice: quarter,
            recovery: reserve + raise,
        }
    }

    fn of_lane(self, lane: QuotaLane) -> i64 {
        match lane {
            QuotaLane::Public => self.public,
            QuotaLane::Confirm => self.confirm,
            QuotaLane::Notice => self.notice,
            QuotaLane::Recovery => self.recovery,
        }
    }
}

/// The UTC day of an instant, `YYYY-MM-DD`.
pub(crate) fn day_of(at: Timestamp) -> String {
    at.to_string().chars().take(10).collect()
}

/// The unit and submitted number of a confirmation's submission, read from the submission row
/// (career site spec §5.7) and never from a candidate: a candidate row that staff hold locked in
/// another unit can neither delay nor expire a confirmation's delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionContact {
    pub business_unit_id: BusinessUnitId,
    /// The submitted E.164 number: personal data, never logged.
    pub phone: String,
}

/// Reads a submission's unit and submitted number when its confirmation code is delivered.
/// The career-site slice implements it over `application_submissions`; no route in this slice
/// creates a `submission_confirm` challenge.
pub trait SubmissionDirectory: Send + Sync + fmt::Debug {
    fn contact<'a>(
        &'a self,
        submission_id: Uuid,
    ) -> BoxFuture<'a, Result<Option<SubmissionContact>, DbError>>;
}

/// This build has no submissions: a confirmation challenge is never delivered.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSubmissions;

impl SubmissionDirectory for NoSubmissions {
    fn contact<'a>(
        &'a self,
        _submission_id: Uuid,
    ) -> BoxFuture<'a, Result<Option<SubmissionContact>, DbError>> {
        Box::pin(async { Ok(None) })
    }
}

/// A delivery this worker claimed and may dispatch after [`authorize_dispatch`].
#[derive(Debug)]
pub struct Claimed {
    pub organization: OrganizationId,
    pub challenge_id: Uuid,
    pub purpose: String,
    pub locale: String,
    /// The E.164 number to send to: personal data, never logged.
    pub destination: String,
    pub attempt: i16,
}

/// Why a challenge was not claimed. None of them sent anything or spent a slot, except
/// `QuotaExhausted`, which wrote its own state.
#[derive(Debug, PartialEq, Eq)]
pub enum NotClaimed {
    /// No such challenge, or it is used or expired.
    Gone,
    /// No candidate holds the number in the challenge's scope: nothing is written for it.
    NoHolders,
    /// Another worker claimed it, or it is past `pending`.
    Taken,
    /// The number's cap or the lane's allowance is spent: `quota_exhausted` is stored.
    QuotaExhausted,
}

/// Claims the delivery of `challenge_id` and reserves its quota, in one transaction that commits
/// before the provider is called.
pub async fn claim(
    pool: &sqlx::PgPool,
    challenge_id: Uuid,
    now: Timestamp,
) -> Result<Result<Claimed, NotClaimed>, DbError> {
    claim_in_scope(pool, challenge_id, now, &NoSubmissions).await
}

/// [`claim`], resolving a `submission_confirm` challenge's unit and destination through
/// `submissions` (ADR 0010 section 5, **Delivery claim**).
pub async fn claim_in_scope(
    pool: &sqlx::PgPool,
    challenge_id: Uuid,
    now: Timestamp,
    submissions: &dyn SubmissionDirectory,
) -> Result<Result<Claimed, NotClaimed>, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let Some(challenge) = sqlx::query(
        "SELECT organization_id, purpose, phone_digest, candidate_id, submission_id, locale,
                (used_at IS NULL AND expires_at > to_timestamp($2::float8 / 1000000)) AS open
         FROM identity_challenges WHERE id = $1",
    )
    .bind(challenge_id)
    .bind(micros(now))
    .fetch_optional(tx.conn())
    .await?
    else {
        tx.rollback().await?;
        return Ok(Err(NotClaimed::Gone));
    };
    let organization: Uuid = challenge.get("organization_id");
    let purpose: String = challenge.get("purpose");
    let digest: Vec<u8> = challenge.get("phone_digest");
    let named: Option<Uuid> = challenge.get("candidate_id");
    let submission_id: Option<Uuid> = challenge.get("submission_id");
    let locale: String = challenge.get("locale");
    let open: bool = challenge.get("open");
    let Some(lane) = QuotaLane::of_purpose(&purpose) else {
        tx.rollback().await?;
        return Ok(Err(NotClaimed::Gone));
    };
    if !open {
        tx.rollback().await?;
        return Ok(Err(NotClaimed::Gone));
    }
    // The scope of the purpose (ADR 0010 section 5): a sign-in covers the organization, a
    // recovery one candidate, and a confirmation its submission's unit, whose number is read
    // from the submission row and never from a candidate.
    let (scope_unit, submitted) = match purpose.as_str() {
        "submission_confirm" => {
            let Some(submission_id) = submission_id else {
                tx.rollback().await?;
                return Ok(Err(NotClaimed::Gone));
            };
            let Some(contact) = submissions.contact(submission_id).await? else {
                tx.rollback().await?;
                return Ok(Err(NotClaimed::NoHolders));
            };
            (Some(contact.business_unit_id), Some(contact.phone))
        }
        _ => (None, None),
    };
    // The holders of the number in that scope, locked FOR SHARE in ascending ID order; a phone
    // that changed meanwhile no longer matches once the lock is granted.
    let holders = sqlx::query(
        "SELECT id, business_unit_id, phone, phone_revision FROM candidates
         WHERE organization_id = $1 AND phone_digest = $2 AND anonymized_at IS NULL
           AND ($3::uuid IS NULL OR id = $3)
           AND ($4::uuid IS NULL OR business_unit_id = $4)
         ORDER BY id FOR SHARE",
    )
    .bind(organization)
    .bind(&digest[..])
    .bind(named)
    .bind(scope_unit.map(BusinessUnitId::as_uuid))
    .fetch_all(tx.conn())
    .await?;
    let destination = submitted.or_else(|| {
        holders
            .first()
            .and_then(|row| row.get::<Option<String>, _>("phone"))
    });
    let Some(destination) = destination else {
        tx.rollback().await?;
        return Ok(Err(NotClaimed::NoHolders));
    };
    sqlx::query(
        "INSERT INTO identity_deliveries (challenge_id, organization_id, delivery)
         VALUES ($1, $2, 'pending') ON CONFLICT DO NOTHING",
    )
    .bind(challenge_id)
    .bind(organization)
    .execute(tx.conn())
    .await?;
    sqlx::query("SAVEPOINT claim").execute(tx.conn()).await?;
    let claimed = sqlx::query(
        "UPDATE identity_deliveries
         SET delivery = 'claimed', claimed_at = to_timestamp($2::float8 / 1000000),
             send_attempts = send_attempts + 1
         WHERE challenge_id = $1 AND delivery = 'pending'
           AND send_attempts < $3
           AND EXISTS (SELECT 1 FROM identity_challenges
                       WHERE id = $1 AND used_at IS NULL
                         AND expires_at > to_timestamp($2::float8 / 1000000))
         RETURNING send_attempts, reserved_lane, reserved_day::text AS reserved_day",
    )
    .bind(challenge_id)
    .bind(micros(now))
    .bind(MAX_ATTEMPTS)
    .fetch_optional(tx.conn())
    .await?;
    let Some(claimed) = claimed else {
        tx.rollback().await?;
        return Ok(Err(NotClaimed::Taken));
    };
    let attempt: i16 = claimed.get("send_attempts");
    let reserved_lane: Option<String> = claimed.get("reserved_lane");
    let reserved_day: Option<String> = claimed.get("reserved_day");
    let today = day_of(now);
    sqlx::query("DELETE FROM identity_delivery_holders WHERE challenge_id = $1")
        .bind(challenge_id)
        .execute(tx.conn())
        .await?;
    for holder in &holders {
        sqlx::query(
            "INSERT INTO identity_delivery_holders
                (challenge_id, organization_id, business_unit_id, candidate_id, phone_revision)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(challenge_id)
        .bind(organization)
        .bind(holder.get::<Uuid, _>("business_unit_id"))
        .bind(holder.get::<Uuid, _>("id"))
        .bind(holder.get::<i32, _>("phone_revision"))
        .execute(tx.conn())
        .await?;
    }
    let reserved_today = reserved_lane.is_some() && reserved_day.as_deref() == Some(&today);
    if !reserved_today
        && !reserve(&mut tx, challenge_id, organization, &digest, lane, &today).await?
    {
        sqlx::query("ROLLBACK TO SAVEPOINT claim")
            .execute(tx.conn())
            .await?;
        sqlx::query("RELEASE SAVEPOINT claim")
            .execute(tx.conn())
            .await?;
        sqlx::query(
            "UPDATE identity_deliveries SET delivery = 'quota_exhausted'
             WHERE challenge_id = $1 AND delivery = 'pending'",
        )
        .bind(challenge_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        return Ok(Err(NotClaimed::QuotaExhausted));
    }
    sqlx::query("RELEASE SAVEPOINT claim")
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(Ok(Claimed {
        organization: OrganizationId::from_uuid(organization),
        challenge_id,
        purpose,
        locale,
        destination,
        attempt,
    }))
}

/// Takes one send of `today` from the number's cap and one from the lane's allowance, both
/// conditional. When either affects no row, `false`; the caller rolls back to its savepoint.
async fn reserve(
    tx: &mut SystemTx,
    challenge_id: Uuid,
    organization: Uuid,
    digest: &[u8],
    lane: QuotaLane,
    today: &str,
) -> Result<bool, DbError> {
    if !take_quota(tx.conn(), organization, digest, lane, today).await? {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE identity_deliveries SET reserved_lane = $2, reserved_day = $3::date
         WHERE challenge_id = $1",
    )
    .bind(challenge_id)
    .bind(lane.as_str())
    .bind(today)
    .execute(tx.conn())
    .await?;
    Ok(true)
}

/// The two conditional takes of a reservation: one send of `today` from the number's cap in the
/// lane and one from the lane's allowance of the organization. Both go through the same
/// statements for a challenge and for a privacy notice, so they share one budget.
pub(crate) async fn take_quota(
    conn: &mut sqlx::PgConnection,
    organization: Uuid,
    digest: &[u8],
    lane: QuotaLane,
    today: &str,
) -> Result<bool, DbError> {
    let ceiling: Option<i32> =
        sqlx::query_scalar("SELECT daily_code_send_ceiling FROM organizations WHERE id = $1")
            .bind(organization)
            .fetch_one(&mut *conn)
            .await?;
    sqlx::query(
        "INSERT INTO identity_send_quota (organization_id, day) VALUES ($1, $2::date)
         ON CONFLICT DO NOTHING",
    )
    .bind(organization)
    .bind(today)
    .execute(&mut *conn)
    .await?;
    let raise: i32 = sqlx::query_scalar(
        "SELECT recovery_raise FROM identity_send_quota WHERE organization_id = $1 AND day = $2::date",
    )
    .bind(organization)
    .bind(today)
    .fetch_one(&mut *conn)
    .await?;
    let allowance = Allowances::of(
        ceiling.map_or(DEFAULT_DAILY_CEILING, i64::from),
        i64::from(raise),
    )
    .of_lane(lane);
    let counter = lane.counter();
    let lane_update = format!(
        "UPDATE identity_send_quota SET {counter} = {counter} + 1
         WHERE organization_id = $1 AND day = $2::date AND {counter} < $3 RETURNING 1"
    );
    let number: Option<i32> = sqlx::query_scalar(
        "INSERT INTO identity_phone_sends AS s (organization_id, phone_digest, lane, day, sends)
         VALUES ($1, $2, $3, $4::date, 1)
         ON CONFLICT (organization_id, phone_digest, lane, day)
         DO UPDATE SET sends = s.sends + 1 WHERE s.sends < $5
         RETURNING 1",
    )
    .bind(organization)
    .bind(digest)
    .bind(lane.number_lane())
    .bind(today)
    .bind(lane.number_cap())
    .fetch_optional(&mut *conn)
    .await?;
    if number.is_none() {
        return Ok(false);
    }
    let lane_row: Option<i32> = sqlx::query_scalar(&lane_update)
        .bind(organization)
        .bind(today)
        .bind(allowance)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(lane_row.is_some())
}

/// What the worker does after the last check.
#[derive(Debug, PartialEq, Eq)]
pub enum Dispatch {
    /// The attempt is authorized: call the provider now.
    Go,
    /// The challenge was revoked or has expired: `failed` is stored, nothing is called.
    Failed,
    /// The UTC day changed after the claim: `pending` is stored again so that the retry claims
    /// and reserves on the new day; both reservations stay counted.
    NewDay,
    /// The delivery is not `claimed` (another worker owns it, or the sweep resolved it).
    NotClaimed,
}

/// The last check before the provider call, and the durable authorization of this attempt.
///
/// It reads the clock again (`now` is the caller's fresh reading) and the rows: the delivery is
/// `claimed`, the challenge is unused and unexpired, and the UTC day is the reserved day. Only then
/// it records `dispatched_attempt = send_attempts`, which verification requires.
pub async fn authorize_dispatch(
    pool: &sqlx::PgPool,
    challenge_id: Uuid,
    now: Timestamp,
) -> Result<Dispatch, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let row = sqlx::query(
        "SELECT d.reserved_day::text AS reserved_day,
                (c.used_at IS NULL AND c.expires_at > to_timestamp($2::float8 / 1000000)) AS open
         FROM identity_deliveries d JOIN identity_challenges c ON c.id = d.challenge_id
         WHERE d.challenge_id = $1 AND d.delivery = 'claimed'",
    )
    .bind(challenge_id)
    .bind(micros(now))
    .fetch_optional(&mut *tx.conn())
    .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(Dispatch::NotClaimed);
    };
    let open: bool = row.get("open");
    let reserved_day: Option<String> = row.get("reserved_day");
    let outcome = if !open {
        sqlx::query(
            "UPDATE identity_deliveries SET delivery = 'failed'
             WHERE challenge_id = $1 AND delivery = 'claimed'",
        )
        .bind(challenge_id)
        .execute(tx.conn())
        .await?;
        Dispatch::Failed
    } else if reserved_day.as_deref() != Some(&day_of(now)) {
        sqlx::query(
            "UPDATE identity_deliveries SET delivery = 'pending'
             WHERE challenge_id = $1 AND delivery = 'claimed'",
        )
        .bind(challenge_id)
        .execute(tx.conn())
        .await?;
        Dispatch::NewDay
    } else {
        sqlx::query(
            "UPDATE identity_deliveries SET dispatched_attempt = send_attempts
             WHERE challenge_id = $1 AND delivery = 'claimed'",
        )
        .bind(challenge_id)
        .execute(tx.conn())
        .await?;
        Dispatch::Go
    };
    tx.commit().await?;
    Ok(outcome)
}

/// How the provider answered the one call of an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// A definitive non-acceptance: the reservation stays, the attempt may be retried.
    NotSent,
    /// The call may have reached the provider: never retried.
    Ambiguous,
}

/// Writes the outcome of the call, `WHERE delivery = 'claimed'`. A `Sent` or `Ambiguous` outcome
/// ends the earlier open recovery codes of the same candidate in the same transaction.
pub async fn record_outcome(
    pool: &sqlx::PgPool,
    challenge_id: Uuid,
    outcome: Outcome,
    now: Timestamp,
) -> Result<bool, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let state = match outcome {
        Outcome::Sent => "sent",
        Outcome::Ambiguous => "ambiguous",
        Outcome::NotSent => "pending",
    };
    let written = sqlx::query(
        "UPDATE identity_deliveries
         SET delivery = CASE WHEN $2 = 'pending' AND send_attempts >= $3 THEN 'failed' ELSE $2 END
         WHERE challenge_id = $1 AND delivery = 'claimed'",
    )
    .bind(challenge_id)
    .bind(state)
    .bind(MAX_ATTEMPTS)
    .execute(tx.conn())
    .await?
    .rows_affected()
        == 1;
    if written && outcome != Outcome::NotSent {
        revoke_earlier_recovery(&mut tx, challenge_id, now).await?;
    }
    tx.commit().await?;
    Ok(written)
}

/// Sets `used_at` on every other open recovery challenge of the candidate that `challenge_id`
/// names and that was issued before it. A challenge of another purpose changes nothing.
async fn revoke_earlier_recovery(
    tx: &mut SystemTx,
    challenge_id: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE identity_challenges o SET used_at = to_timestamp($2::float8 / 1000000)
         FROM identity_challenges n
         WHERE n.id = $1 AND n.purpose = 'recovery'
           AND o.organization_id = n.organization_id AND o.candidate_id = n.candidate_id
           AND o.purpose = 'recovery' AND o.used_at IS NULL AND o.issue_seq < n.issue_seq",
    )
    .bind(challenge_id)
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Sets every claim older than [`STALE_CLAIM`] to `ambiguous`: a row left `claimed` is potentially
/// billed and is never retried. Returns how many it resolved.
pub async fn sweep_stale_claims(pool: &sqlx::PgPool, now: Timestamp) -> Result<usize, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let cutoff = now.checked_sub(STALE_CLAIM).unwrap_or(Timestamp::MIN);
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE identity_deliveries SET delivery = 'ambiguous'
         WHERE delivery = 'claimed' AND claimed_at < to_timestamp($1::float8 / 1000000)
         RETURNING challenge_id",
    )
    .bind(micros(cutoff))
    .fetch_all(tx.conn())
    .await?;
    for id in &ids {
        revoke_earlier_recovery(&mut tx, *id, now).await?;
    }
    tx.commit().await?;
    Ok(ids.len())
}
