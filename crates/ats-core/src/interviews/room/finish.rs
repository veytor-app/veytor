use super::*;
use crate::{
    extensions::interviewer::{Attempt, AttemptMode, AttemptStatus},
    privacy::audit::{Actor, AuditEvent},
};
use std::time::Duration;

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
        let actor = Actor::Candidate(self.link.candidate);
        let attempt = self.finalize(id, reason, actor).await?;
        self.commit().await?;
        Ok(attempt)
    }

    /// Only `Completed` needs consent: an attempt must be able to end without it.
    pub(super) async fn finalize(
        &mut self,
        id: InterviewAttemptId,
        reason: Finish,
        actor: Actor,
    ) -> Result<Attempt, Error> {
        if !self.is_open() || self.active != Some(id) {
            return Err(Error::StateConflict);
        }
        if matches!(reason, Finish::Completed) {
            self.require_consent()?;
        }
        let mut attempt = self.current_attempt().await?.ok_or(Error::StateConflict)?;
        if matches!(reason, Finish::Completed) && !self.all_answered(id, &attempt).await? {
            return Err(Error::StateConflict);
        }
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
        self.audit(
            actor,
            AuditEvent::InterviewAttemptEnded {
                interview_id: self.link.interview,
                attempt_id: id,
                mode: attempt.mode.as_str(),
                number: attempt.number,
                status: label,
            },
        )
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
        } else if matches!(reason, Finish::Completed)
            || self.state.official_attempts_used == self.state.max_official_attempts
        {
            self.final_interview(id, matches!(reason, Finish::Completed), actor)
                .await?;
        }
        attempt.question = None;
        attempt.status = status;
        Ok(attempt)
    }
}

impl LockedRoom {
    pub(super) async fn all_answered(
        &mut self,
        id: InterviewAttemptId,
        attempt: &Attempt,
    ) -> Result<bool, Error> {
        if attempt.answered < attempt.total {
            return Ok(false);
        }
        let ready = sqlx::query_scalar(&tenant_sql(
            "SELECT NOT EXISTS (
                SELECT 1 FROM jsonb_array_elements(a.plan) q
                WHERE NOT EXISTS (SELECT 1 FROM interview_turns t
                    WHERE t.organization_id=a.organization_id AND t.business_unit_id=a.business_unit_id
                     AND t.attempt_id=a.id AND t.kind='answer' AND t.text <> ''
                     AND t.question_id=q->>'question_id'))
              AND NOT EXISTS (SELECT 1 FROM interview_turns f
                WHERE f.organization_id=a.organization_id AND f.business_unit_id=a.business_unit_id
                 AND f.attempt_id=a.id AND f.kind='follow_up' AND NOT EXISTS (
                    SELECT 1 FROM interview_turns t WHERE t.organization_id=f.organization_id
                     AND t.business_unit_id=f.business_unit_id AND t.attempt_id=f.attempt_id
                     AND t.question_id=f.question_id AND t.seq > f.seq AND t.kind='answer' AND t.text <> ''))
             FROM interview_attempts a
             WHERE /*tenant*/a.organization_id=$1 AND a.business_unit_id=$2 AND a.id=$3",
        )).bind(self.link.org.as_uuid()).bind(self.link.unit.as_uuid()).bind(id.as_uuid()).fetch_one(self.tx.conn()).await?;
        Ok(ready)
    }

    async fn final_interview(
        &mut self,
        id: InterviewAttemptId,
        completed: bool,
        actor: Actor,
    ) -> Result<(), Error> {
        use crate::interviews::{Segment, Speaker, synthesis, transcripts};
        use crate::repo::object_deletions::{self, DeletionReason, Due, NewDeletion};
        let org = self.link.org.as_uuid();
        let unit = self.link.unit.as_uuid();
        let interview = self.link.interview.as_uuid();
        // Without consent no attempt is chosen, so no content is kept.
        let consented = self.consent.is_some();
        let chosen: Option<Uuid> = sqlx::query_scalar(&tenant_sql(
            "SELECT a.id FROM interview_attempts a JOIN interview_turns t
              ON t.organization_id=a.organization_id AND t.business_unit_id=a.business_unit_id
              AND t.attempt_id=a.id AND t.kind='answer' AND t.text <> ''
             WHERE /*tenant*/a.organization_id=$1 AND a.business_unit_id=$2 AND a.interview_id=$3
              AND a.mode='official' AND (NOT $4 OR a.id=$5) AND $6
             GROUP BY a.id, a.number ORDER BY count(*) DESC, a.number ASC LIMIT 1",
        ))
        .bind(org)
        .bind(unit)
        .bind(interview)
        .bind(completed)
        .bind(id.as_uuid())
        .bind(consented)
        .fetch_optional(self.tx.conn())
        .await?;
        let mut duration_ms = None;
        let segments = if let Some(chosen) = chosen {
            let turns: Vec<(String, i32, i32, String)> = sqlx::query_as(&tenant_sql(
                "SELECT kind,start_ms,end_ms,text FROM interview_turns
                 WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND attempt_id=$3
                 AND (kind <> 'answer' OR text <> '') ORDER BY seq",
            ))
            .bind(org)
            .bind(unit)
            .bind(chosen)
            .fetch_all(self.tx.conn())
            .await?;
            let segments: Vec<_> = turns
                .into_iter()
                .enumerate()
                .map(|(index, (kind, start, end, text))| Segment {
                    segment_id: index as u32 + 1,
                    speaker: if kind == "answer" {
                        Speaker::Candidate
                    } else {
                        Speaker::InterviewerAi
                    },
                    start_ms: start as u32,
                    end_ms: end as u32,
                    text,
                })
                .collect();
            transcripts::index_segments(
                &mut self.tx,
                self.link.unit,
                self.link.interview,
                &segments,
            )
            .await?;
            duration_ms = segments.last().map(|segment| segment.end_ms as i32);
            Some(Json(segments))
        } else {
            None
        };
        let status = if completed {
            InterviewStatus::Completed
        } else {
            InterviewStatus::Incomplete
        };
        sqlx::query(&tenant_sql(
            "UPDATE interviews SET status=$4, transcript_segments_json=$5,
             transcript_source=CASE WHEN $5::jsonb IS NOT NULL THEN 'ai_room' END,
             duration_ms=$6, completed_at=CASE WHEN $4='completed' THEN $7::text::timestamptz END
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3",
        ))
        .bind(org)
        .bind(unit)
        .bind(interview)
        .bind(if completed { "completed" } else { "incomplete" })
        .bind(segments)
        .bind(duration_ms)
        .bind(self.now.to_string())
        .execute(self.tx.conn())
        .await?;
        self.state.status = Json(status);
        // The draft reads the transcript written above, and commits with it.
        if chosen.is_some() {
            let now = self.now;
            synthesis::enqueue(
                &mut self.tx,
                self.link.unit,
                self.link.interview,
                &move || now,
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        }
        if completed {
            let interview_id = self.link.interview;
            self.audit(actor, AuditEvent::InterviewCompleted { interview_id })
                .await?;
        }
        let discarded: Vec<(Uuid, Option<String>)> = sqlx::query_as(&tenant_sql(
            "SELECT id,recording_object_key FROM interview_attempts
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND interview_id=$3
              AND id IS DISTINCT FROM $4 AND mode='official'",
        ))
        .bind(org)
        .bind(unit)
        .bind(interview)
        .bind(chosen)
        .fetch_all(self.tx.conn())
        .await?;
        for (attempt, key) in discarded {
            sqlx::query(&tenant_sql(
                "DELETE FROM interview_turns WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND attempt_id=$3",
            )).bind(org).bind(unit).bind(attempt).execute(self.tx.conn()).await?;
            if let Some(key) = key {
                let object_key = crate::storage::ObjectKey::parse_stored(&key)
                    .map_err(|_| Error::Unavailable)?;
                object_deletions::schedule(
                    &mut self.tx,
                    &NewDeletion {
                        object_key: &object_key,
                        reason: DeletionReason::Disposed,
                        erasure_request_id: None,
                        due: Due::AtOnce,
                    },
                    self.now,
                )
                .await
                .map_err(|_| Error::Unavailable)?;
            }
        }
        sqlx::query(&tenant_sql(
            "UPDATE interview_attempts SET plan=NULL, recording_object_key=NULL, recording_size_bytes=NULL,
              recording_sha256=NULL
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND interview_id=$3
              AND id IS DISTINCT FROM $4 AND mode='official'",
        )).bind(org).bind(unit).bind(interview).bind(chosen).execute(self.tx.conn()).await?;
        self.attach_chosen_recording().await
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
        if self.past_grace(id, received).await? {
            // The deadline job or the sweep may have ended the attempt already.
            if self.is_open() && self.active == Some(id) {
                self.finish(id, Finish::TimedOut).await?;
            }
            return Err(Error::TimeOver);
        }
        self.require_active(id)?;
        Ok(self)
    }

    async fn past_grace(&mut self, id: InterviewAttemptId, at: Timestamp) -> Result<bool, Error> {
        past_grace(self.deadline_micros(id).await?, at)
    }

    pub(super) async fn deadline_micros(&mut self, id: InterviewAttemptId) -> Result<i64, Error> {
        let deadline: i64 = sqlx::query_scalar(&tenant_sql(
            "SELECT (extract(epoch FROM deadline_at)*1000000)::bigint FROM interview_attempts
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(self.tx.conn())
        .await?;
        Ok(deadline)
    }
}

/// The last instant at which an answer is still received in time.
fn cutoff(deadline: i64) -> Result<Timestamp, Error> {
    Timestamp::from_microsecond(deadline)
        .and_then(|deadline| deadline.checked_add(super::attempts::GRACE))
        .map_err(|_| Error::Unavailable)
}

fn past_grace(deadline: i64, at: Timestamp) -> Result<bool, Error> {
    Ok(at > cutoff(deadline)?)
}

/// How long the recovery of an attempt still has to wait; `None` once it is due,
/// which includes the cutoff itself.
fn until_due(deadline: i64, now: Timestamp) -> Result<Option<Duration>, Error> {
    let left = cutoff(deadline)?.duration_since(now);
    Ok((left.is_positive()).then(|| left.unsigned_abs()))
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
        if expected.is_some_and(|attempt| attempt != id.as_uuid()) {
            return Ok(false);
        }
        if let Some(wait) = until_due(room.deadline_micros(id).await?, room.now)? {
            if expected.is_some() {
                let job = AttemptDeadline {
                    organization_id: org,
                    business_unit_id: unit,
                    interview_id: interview,
                    attempt_id: id.as_uuid(),
                };
                crate::talent::queue::enqueue(room.tx.conn(), ATTEMPT_DEADLINE_JOB, &job, wait)
                    .await?;
                room.commit().await?;
            }
            return Ok(false);
        }
        room.finalize(id, Finish::TimedOut, Actor::System).await?;
        room.active = None;
    } else if expected.is_some() || room.now < room.expires_at() {
        return Ok(false);
    }
    if expected.is_none() && room.is_open() && room.now >= room.expires_at() {
        room.change(revoke::Change::Expire, Actor::System).await?;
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
               OR (a.id IS NULL AND i.expires_at <= clock_timestamp()))
         ORDER BY i.id",
    ).fetch_all(tx.conn()).await?;
    tx.commit().await?;
    let mut changed = 0;
    let mut failed = None;
    for (org, unit, interview) in due {
        match process(pool, org, unit, interview, None).await {
            Ok(true) => changed += 1,
            Ok(false) | Err(Error::NotFound | Error::InvalidToken | Error::StateConflict) => (),
            // One interview that fails must not hold back the others.
            Err(error) => failed = failed.or(Some(error)),
        }
    }
    failed.map_or(Ok(changed), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn grace_is_inclusive_to_the_microsecond(
            deadline in -2_000_000_000_000_000i64..2_000_000_000_000_000,
            offset in -60_000_000i64..60_000_000,
        ) {
            let receipt = Timestamp::from_microsecond(deadline + offset).unwrap();
            prop_assert_eq!(past_grace(deadline,receipt).unwrap(), offset > 30_000_000);
        }

        #[test]
        fn recovery_is_due_from_the_cutoff_on(
            deadline in -2_000_000_000_000_000i64..2_000_000_000_000_000,
            offset in -60_000_000i64..60_000_000,
        ) {
            let now = Timestamp::from_microsecond(deadline + offset).unwrap();
            let wait = (offset < 30_000_000)
                .then(|| Duration::from_micros((30_000_000 - offset) as u64));
            prop_assert_eq!(until_due(deadline,now).unwrap(), wait);
        }
    }

    #[test]
    fn recovery_is_due_exactly_at_the_cutoff() {
        let now = Timestamp::from_microsecond(30_000_000).unwrap();
        assert_eq!(until_due(0, now).unwrap(), None);
    }
}
