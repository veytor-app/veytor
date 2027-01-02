//! The AI interview room: the link check that runs before any room data is read, and short
//! transactions under row locks. No provider call holds these locks.
mod attachment;
mod attempts;
mod consent;
mod finish;
mod link;
mod planning;
pub use planning::{Anchors, PlanCheck, PlanInput};
mod revoke;
mod staff;
mod turns;
use super::{InterviewStatus, privacy};
use crate::{
    country_packs::Purpose,
    db::DbError,
    extensions::interviewer::Error,
    ids::{ApplicationId, BusinessUnitId, CandidateId, InterviewAttemptId, InterviewId, JobId},
    privacy::guard::{ConsentError, ConsentProof, require_active_consent},
    repo::{self, tenant_sql},
    tenancy::{TenantScope, TenantTx},
};
pub use attachment::discard_upload;
pub use attempts::{ATTEMPT_DEADLINE_JOB, AttemptDeadline};
pub use consent::{OPT_OUT_NOTICE_JOB, OptOutNotice};
pub use finish::{EXPIRE_SWEEP_JOB, Finish, attempt_deadline, expire_sweep};
use jiff::Timestamp;
pub use link::{KEY_VARIABLE, RoomKey, RoomLink, admit, authenticate};
pub(crate) use revoke::contact_corrected;
pub use revoke::expire;
use sqlx::{PgPool, types::Json};
pub use staff::{Mail, history, invite, manage};
pub use turns::{Claimed, TurnCheck, TurnClaim, TurnInput};
use uuid::Uuid;

impl From<DbError> for Error {
    fn from(_: DbError) -> Self {
        Self::Unavailable
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

#[derive(sqlx::FromRow)]
struct State {
    status: Json<InterviewStatus>,
    link_version: i32,
    expires_at: i64,
    job_id: Uuid,
    locale: String,
    question_count: i16,
    practice_attempts_used: i16,
    official_attempts_used: i16,
    max_practice_attempts: i16,
    max_official_attempts: i16,
}

impl RoomLink {
    /// Lock the candidate, application, interview and requested attempt in A6 order.
    /// Repeat this after external work, even with an authenticated link.
    pub async fn lock(
        &self,
        pool: &PgPool,
        attempt: Option<InterviewAttemptId>,
    ) -> Result<LockedRoom, Error> {
        self.lock_with(pool, attempt, false).await
    }

    async fn lock_with(
        &self,
        pool: &PgPool,
        attempt: Option<InterviewAttemptId>,
        exclusive: bool,
    ) -> Result<LockedRoom, Error> {
        let mut tx = TenantTx::begin_read_committed(pool, &TenantScope::new(self.org)).await?;
        let candidate = if exclusive {
            repo::candidates::get_for_update(&mut tx, self.unit, self.candidate).await?
        } else {
            repo::candidates::get_for_share(&mut tx, self.unit, self.candidate).await?
        }
        .filter(|c| !c.is_anonymized())
        .ok_or(Error::InvalidToken)?;
        let application =
            repo::applications::lock_for_interview(&mut tx, self.unit, self.application.as_uuid())
                .await?
                .filter(|a| a.candidate_id == self.candidate.as_uuid())
                .ok_or(Error::InvalidToken)?;
        let state: State = sqlx::query_as(&tenant_sql(concat!(
            privacy::before_withdrawal!(
                "SELECT to_jsonb(i.status) AS status, i.link_version,
            (extract(epoch FROM i.expires_at)*1000000)::bigint AS expires_at,
            i.job_id, i.locale, i.question_count, i.practice_attempts_used,
            i.official_attempts_used, i.max_practice_attempts, i.max_official_attempts
            FROM interviews i WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2
            AND i.id = $3 AND i.application_id = $4 AND i.candidate_id = $5 AND i.job_id = $6
            AND i.kind = 'ai_autonomous_voice' AND i.status <> 'purged' AND i.expires_at IS NOT NULL
            AND i.question_count IS NOT NULL"
            ),
            " FOR UPDATE OF i"
        )))
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.interview.as_uuid())
        .bind(self.application.as_uuid())
        .bind(self.candidate.as_uuid())
        .bind(application.job_id)
        .fetch_optional(tx.conn())
        .await?
        .ok_or(Error::InvalidToken)?;
        let attempts: Vec<(Uuid, String)> = sqlx::query_as(&tenant_sql(
            "SELECT id,status FROM interview_attempts WHERE /*tenant*/organization_id = $1
             AND business_unit_id = $2 AND interview_id = $3 ORDER BY id FOR UPDATE",
        ))
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.interview.as_uuid())
        .fetch_all(tx.conn())
        .await?;
        let now = database_now(&mut tx).await?;
        if state.link_version != self.version {
            return Err(Error::InvalidToken);
        }
        if matches!(
            state.status.0,
            InterviewStatus::Cancelled | InterviewStatus::OptedOut | InterviewStatus::Expired
        ) {
            return Err(Error::StateConflict);
        }
        if attempt.is_some_and(|id| !attempts.iter().any(|a| a.0 == id.as_uuid())) {
            return Err(Error::StateConflict);
        }
        let active = attempts
            .iter()
            .find(|a| a.1 == "in_progress")
            .map(|a| InterviewAttemptId::from_uuid(a.0));
        let consent = match require_active_consent(
            &mut tx,
            self.unit,
            self.candidate,
            Purpose::InterviewRecording,
            now,
        )
        .await
        {
            Ok(proof) => Some(proof),
            Err(ConsentError::NoActiveConsent { .. }) => None,
            Err(_) => return Err(Error::Unavailable),
        };
        Ok(LockedRoom {
            tx,
            link: *self,
            candidate,
            state,
            active,
            now,
            consent,
        })
    }
}

async fn database_now(tx: &mut TenantTx) -> Result<Timestamp, Error> {
    let micros =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp())*1000000)::bigint")
            .fetch_one(tx.conn())
            .await?;
    Ok(repo::from_micros(micros))
}

pub struct LockedRoom {
    tx: TenantTx,
    link: RoomLink,
    candidate: repo::candidates::Candidate,
    state: State,
    active: Option<InterviewAttemptId>,
    now: Timestamp,
    consent: Option<ConsentProof>,
}

impl LockedRoom {
    pub fn application_id(&self) -> ApplicationId {
        self.link.application
    }
    pub fn interview_id(&self) -> InterviewId {
        self.link.interview
    }
    pub fn candidate_id(&self) -> CandidateId {
        self.link.candidate
    }
    pub fn business_unit_id(&self) -> BusinessUnitId {
        self.link.unit
    }
    pub fn job_id(&self) -> JobId {
        JobId::from_uuid(self.state.job_id)
    }
    pub fn now(&self) -> Timestamp {
        self.now
    }
    pub fn expires_at(&self) -> Timestamp {
        repo::from_micros(self.state.expires_at)
    }
    pub fn status(&self) -> InterviewStatus {
        self.state.status.0
    }
    pub fn active_attempt(&self) -> Option<InterviewAttemptId> {
        self.active
    }
    pub fn question_count(&self) -> u16 {
        self.state.question_count as u16
    }
    pub fn require_consent(&self) -> Result<&ConsentProof, Error> {
        self.consent.as_ref().ok_or(Error::ConsentRequired)
    }
    pub fn require_start(&self) -> Result<&ConsentProof, Error> {
        if !self.is_open() || self.now >= self.expires_at() {
            return Err(Error::StateConflict);
        }
        if let Some(attempt) = self.active {
            return Err(Error::AttemptInProgress(attempt));
        }
        self.require_consent()
    }
    pub fn require_active(&self, attempt: InterviewAttemptId) -> Result<&ConsentProof, Error> {
        if !self.is_open() || self.active != Some(attempt) {
            return Err(Error::StateConflict);
        }
        self.require_consent()
    }
    fn is_open(&self) -> bool {
        matches!(
            self.status(),
            InterviewStatus::Invited | InterviewStatus::InProgress
        )
    }
    pub fn transaction(&mut self) -> &mut TenantTx {
        &mut self.tx
    }
    pub async fn commit(self) -> Result<(), Error> {
        Ok(self.tx.commit().await?)
    }
}
