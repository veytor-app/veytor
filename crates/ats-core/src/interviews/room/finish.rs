use super::*;
use crate::extensions::interviewer::{Attempt, AttemptMode, AttemptStatus};

/// A turn may finish an attempt only after its last answer has been stored.
pub enum Finish {
    Candidate,
    Completed,
    TimedOut,
}

impl LockedRoom {
    pub async fn finish(
        mut self,
        id: InterviewAttemptId,
        reason: Finish,
    ) -> Result<Attempt, Error> {
        let attempt = self.finalize(id, reason).await?;
        self.commit().await?;
        Ok(attempt)
    }

    async fn finalize(&mut self, id: InterviewAttemptId, reason: Finish) -> Result<Attempt, Error> {
        self.require_active(id)?;
        let mut attempt = self.current_attempt().await?.ok_or(Error::StateConflict)?;
        let (status, label) = match reason {
            Finish::Candidate => (AttemptStatus::EndedByCandidate, "ended_by_candidate"),
            Finish::TimedOut => (AttemptStatus::TimedOut, "timed_out"),
            Finish::Completed => (AttemptStatus::Completed, "completed"),
        };
        let org = self.link.org.as_uuid();
        let unit = self.link.unit.as_uuid();
        sqlx::query(&tenant_sql(
            "UPDATE interview_attempts SET status = $4, ended_at = $5::text::timestamptz
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(org)
        .bind(unit)
        .bind(id.as_uuid())
        .bind(label)
        .bind(self.now.to_string())
        .execute(self.tx.conn())
        .await?;
        if matches!(attempt.mode, AttemptMode::Practice) {
            sqlx::query(&tenant_sql(
                "DELETE FROM interview_turns WHERE /*tenant*/organization_id = $1
                 AND business_unit_id = $2 AND attempt_id = $3",
            ))
            .bind(org)
            .bind(unit)
            .bind(id.as_uuid())
            .execute(self.tx.conn())
            .await?;
        }
        attempt.question = None;
        attempt.status = status;
        Ok(attempt)
    }
}

pub const EXPIRE_SWEEP_JOB: &str = "interviews.expire_sweep";

/// The body receipt time decides admission. A late answer also closes the attempt.
impl LockedRoom {
    pub async fn admit_answer(
        mut self,
        id: InterviewAttemptId,
        received: Timestamp,
    ) -> Result<Self, Error> {
        self.require_active(id)?;
        if self.past_grace(id, received).await? {
            self.finish(id, Finish::TimedOut).await?;
            return Err(Error::TimeOver);
        }
        Ok(self)
    }

    async fn past_grace(&mut self, id: InterviewAttemptId, at: Timestamp) -> Result<bool, Error> {
        let deadline: i64 = sqlx::query_scalar(&tenant_sql(
            "SELECT (extract(epoch FROM deadline_at)*1000000)::bigint FROM interview_attempts
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(self.tx.conn())
        .await?;
        let cutoff = Timestamp::from_microsecond(deadline)
            .and_then(|deadline| deadline.checked_add(super::attempts::GRACE))
            .map_err(|_| Error::Unavailable)?;
        Ok(at > cutoff)
    }
}

async fn process(
    pool: &PgPool,
    org: Uuid,
    unit: Uuid,
    interview: Uuid,
    expected: Option<Uuid>,
) -> Result<bool, Error> {
    let link = staff::locate(
        pool,
        crate::ids::OrganizationId::from_uuid(org),
        BusinessUnitId::from_uuid(unit),
        InterviewId::from_uuid(interview),
    )
    .await?;
    let mut room = link.lock_with(pool, None, expected.is_none()).await?;
    if !room.is_open() {
        return Ok(false);
    }
    if let Some(id) = room.active {
        if expected.is_some_and(|attempt| attempt != id.as_uuid())
            || !room.past_grace(id, room.now).await?
        {
            return Ok(false);
        }
        room.finalize(id, Finish::TimedOut).await?;
        room.active = None;
    } else if expected.is_some() || room.now < room.expires_at() {
        return Ok(false);
    }
    if expected.is_none() && room.is_open() && room.now >= room.expires_at() {
        room.change(revoke::Change::Expire, crate::privacy::audit::Actor::System)
            .await?;
    }
    room.commit().await?;
    Ok(true)
}

pub async fn attempt_deadline(pool: &PgPool, job: AttemptDeadline) -> Result<bool, Error> {
    match process(
        pool,
        job.organization_id,
        job.business_unit_id,
        job.interview_id,
        Some(job.attempt_id),
    )
    .await
    {
        Err(Error::NotFound | Error::InvalidToken | Error::StateConflict) => Ok(false),
        result => result,
    }
}

/// The system transaction reads identifiers only. Each candidate is rechecked
/// under tenant locks after the discovery transaction has released its connection.
pub async fn expire_sweep(pool: &PgPool) -> Result<usize, Error> {
    let mut tx = crate::tenancy::SystemTx::begin(pool).await?;
    let due: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT i.organization_id,i.business_unit_id,i.id FROM interviews i
         LEFT JOIN interview_attempts a ON a.organization_id=i.organization_id
          AND a.business_unit_id=i.business_unit_id AND a.interview_id=i.id AND a.status='in_progress'
         WHERE i.kind='ai_autonomous_voice' AND i.status IN ('invited','in_progress')
          AND (a.deadline_at + interval '30 seconds' < clock_timestamp()
               OR (a.id IS NULL AND i.expires_at <= clock_timestamp()))",
    ).fetch_all(tx.conn()).await?;
    tx.commit().await?;
    let mut changed = 0;
    for (org, unit, interview) in due {
        match process(pool, org, unit, interview, None).await {
            Ok(true) => changed += 1,
            Ok(false) | Err(Error::NotFound | Error::InvalidToken | Error::StateConflict) => (),
            Err(error) => return Err(error),
        }
    }
    Ok(changed)
}
