use super::*;
use crate::{
    extensions::interviewer::AttemptMode,
    privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject},
    repo::object_deletions::{self, DeletionReason, Due, NewDeletion},
    storage::ObjectKey,
};

/// The caller already holds the candidate's exclusive lock. A contact change
/// invalidates even a still-current link when the original address is restored.
pub(crate) async fn contact_corrected(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    let org = tx.organization_id().as_uuid();
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(
        "SELECT application_id,id FROM interviews WHERE /*tenant*/organization_id = $1
           AND business_unit_id = $2 AND candidate_id = $3 AND kind = 'ai_autonomous_voice'
           AND status IN ('invited','in_progress') ORDER BY application_id,id",
    ))
    .bind(org)
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .fetch_all(tx.conn())
    .await?;
    for (application, _) in &rows {
        repo::applications::lock_for_interview(tx, unit, *application).await?;
    }
    for (_, id) in rows {
        sqlx::query(&tenant_sql(
            "UPDATE interviews SET link_version = link_version + 1
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(org)
        .bind(unit.as_uuid())
        .bind(id)
        .execute(tx.conn())
        .await?;
        // A contact write has no actor of its own.
        let interview = InterviewId::from_uuid(id);
        discard(tx, unit, candidate, interview, Actor::System, now, None).await?;
    }
    Ok(())
}

/// Ends the active attempt and removes what it holds. A change to a final state without a
/// transcript removes what every attempt holds (§6.1). A resend and a contact correction
/// (`None`) leave the interview open, so its ended attempts stay.
async fn discard(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    interview: InterviewId,
    actor: Actor,
    now: Timestamp,
    change: Option<&Change>,
) -> Result<(), DbError> {
    let every_attempt = matches!(
        change,
        Some(Change::Cancel | Change::OptOut | Change::Expire)
    );
    let end = match change {
        Some(Change::OptOut) => "ended_by_candidate",
        _ => "timed_out",
    };
    let org = tx.organization_id().as_uuid();
    let attempts: Vec<(Uuid,Option<String>,String,i16,String)> = sqlx::query_as(&tenant_sql(
        "SELECT id,recording_object_key,mode,number,status FROM interview_attempts WHERE /*tenant*/organization_id = $1
           AND business_unit_id = $2 AND interview_id = $3 AND ($4 OR status = 'in_progress')
           ORDER BY id FOR UPDATE"))
        .bind(org).bind(unit.as_uuid()).bind(interview.as_uuid()).bind(every_attempt).fetch_all(tx.conn()).await?;
    for (attempt, key, mode, number, status) in attempts {
        sqlx::query(&tenant_sql(
            "DELETE FROM interview_turns WHERE /*tenant*/organization_id = $1
            AND business_unit_id = $2 AND attempt_id = $3",
        ))
        .bind(org)
        .bind(unit.as_uuid())
        .bind(attempt)
        .execute(tx.conn())
        .await?;
        sqlx::query(&tenant_sql(
            "UPDATE interview_attempts SET
            status = CASE WHEN status = 'in_progress' THEN $4 ELSE status END,
            ended_at = COALESCE(ended_at, $5::text::timestamptz),
            recording_object_key = NULL, recording_size_bytes = NULL,
            recording_sha256 = NULL, plan = NULL
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(org)
        .bind(unit.as_uuid())
        .bind(attempt)
        .bind(end)
        .bind(now.to_string())
        .execute(tx.conn())
        .await?;
        if status == "in_progress" {
            let mode = if mode == "official" {
                AttemptMode::Official
            } else {
                AttemptMode::Practice
            };
            repo::audit_logs::append(
                tx,
                &NewAuditEntry {
                    business_unit_id: Some(unit),
                    actor,
                    subject: Subject::Candidate(candidate),
                    event: AuditEvent::InterviewAttemptEnded {
                        interview_id: interview,
                        attempt_id: InterviewAttemptId::from_uuid(attempt),
                        mode: mode.as_str(),
                        number: number as u16,
                        status: end,
                    },
                    trace_id: None,
                    occurred_at: now,
                },
            )
            .await?;
        }
        if let Some(key) = key {
            let key = ObjectKey::parse_stored(&key).map_err(|e| DbError::Query(Box::new(e)))?;
            object_deletions::schedule(
                tx,
                &NewDeletion {
                    object_key: &key,
                    reason: DeletionReason::Disposed,
                    erasure_request_id: None,
                    due: Due::AtOnce,
                },
                now,
            )
            .await
            .map_err(|e| DbError::Query(Box::new(e)))?;
        }
    }
    Ok(())
}

pub(super) enum Change {
    Resend,
    Cancel,
    OptOut,
    Expire,
}

impl LockedRoom {
    pub(super) async fn change(&mut self, change: Change, actor: Actor) -> Result<(), Error> {
        if !self.is_open() {
            return Err(Error::StateConflict);
        }
        let interview_id = self.link.interview;
        // `None` keeps the status: a resend only replaces the link.
        let (status, event) = match change {
            // A resend ends a running attempt, so with none left it would send a useless link.
            Change::Resend
                if self.state.official_attempts_used >= self.state.max_official_attempts =>
            {
                return Err(Error::StateConflict);
            }
            Change::Resend => (None, AuditEvent::InterviewResent { interview_id }),
            Change::Cancel => (
                Some("cancelled"),
                AuditEvent::InterviewCancelled { interview_id },
            ),
            Change::OptOut => (
                Some("opted_out"),
                AuditEvent::InterviewOptedOut { interview_id },
            ),
            Change::Expire if self.active.is_none() && self.now >= self.expires_at() => (
                Some("expired"),
                AuditEvent::InterviewExpired { interview_id },
            ),
            Change::Expire => return Err(Error::StateConflict),
        };
        discard(
            &mut self.tx,
            self.link.unit,
            self.link.candidate,
            interview_id,
            actor,
            self.now,
            Some(&change),
        )
        .await?;
        self.link.version = sqlx::query_scalar(&tenant_sql(
            "UPDATE interviews SET link_version = link_version + 1, status = COALESCE($4, status),
               opted_out_at = CASE WHEN $4 = 'opted_out' THEN $5::text::timestamptz END
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 RETURNING link_version"))
            .bind(self.link.org.as_uuid()).bind(self.link.unit.as_uuid()).bind(interview_id.as_uuid())
            .bind(status).bind(self.now.to_string()).fetch_one(self.tx.conn()).await?;
        self.audit(actor, event).await
    }

    pub(super) async fn audit(&mut self, actor: Actor, event: AuditEvent) -> Result<(), Error> {
        repo::audit_logs::append(
            &mut self.tx,
            &NewAuditEntry {
                business_unit_id: Some(self.link.unit),
                actor,
                subject: Subject::Candidate(self.link.candidate),
                event,
                trace_id: None,
                occurred_at: self.now,
            },
        )
        .await?;
        Ok(())
    }
}

/// A sweep candidate is only a hint. The locked transaction decides whether it has expired.
pub async fn expire(
    pool: &PgPool,
    org: crate::ids::OrganizationId,
    unit: BusinessUnitId,
    id: InterviewId,
) -> Result<bool, Error> {
    let link = staff::locate(pool, org, unit, id).await?;
    let mut room = match link.lock_with(pool, None, true).await {
        Ok(room) => room,
        Err(Error::StateConflict | Error::InvalidToken) => return Ok(false),
        Err(e) => return Err(e),
    };
    if !room.is_open() || room.active.is_some() || room.now < room.expires_at() {
        return Ok(false);
    }
    room.change(Change::Expire, Actor::System).await?;
    room.commit().await?;
    Ok(true)
}
