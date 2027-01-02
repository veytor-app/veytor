use super::*;
use crate::extensions::interviewer::{Attempt, AttemptMode, AttemptStatus, Question, QuestionKind};
use std::time::Duration;

pub const ATTEMPT_DEADLINE_JOB: &str = "interviews.attempt_deadline";
pub(super) const GRACE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct AttemptDeadline {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub interview_id: Uuid,
    pub attempt_id: Uuid,
}

impl LockedRoom {
    pub async fn start_practice(mut self) -> Result<Attempt, Error> {
        self.require_start()?;
        if self.state.practice_attempts_used >= self.state.max_practice_attempts {
            return Err(Error::AttemptsExhausted {
                mode: AttemptMode::Practice,
                limit: self.state.max_practice_attempts as u16,
            });
        }
        let number = self.state.practice_attempts_used + 1;
        let id = Uuid::new_v4();
        let org = self.link.org.as_uuid();
        let unit = self.link.unit.as_uuid();
        let interview = self.link.interview.as_uuid();
        let duration = Duration::from_secs(120);
        let deadline = self
            .now
            .checked_add(duration)
            .map_err(|_| Error::Unavailable)?;
        let locale = crate::country_packs::NoticeLocale::parse(&self.state.locale)
            .ok_or(Error::Unavailable)?;
        let unit_record = repo::business_units::get(&mut self.tx, self.link.unit)
            .await?
            .ok_or(Error::NotFound)?;
        let country = crate::country_packs::CountryCode::parse(&unit_record.country_code)
            .ok_or(Error::Unavailable)?;
        let pack = crate::country_packs::CountryPackRegistry::for_country(country);
        let question = Question {
            question_id: Uuid::new_v4(),
            kind: QuestionKind::Question,
            text: pack.practice_question(locale).to_owned(),
        };
        sqlx::query(&tenant_sql(
            "UPDATE interviews SET practice_attempts_used = $4
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(org)
        .bind(unit)
        .bind(interview)
        .bind(number)
        .execute(self.tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO interview_attempts
             (organization_id,business_unit_id,interview_id,id,mode,number,status,started_at,deadline_at)
             VALUES ($1,$2,$3,$4,'practice',$5,'in_progress',$6::text::timestamptz,$7::text::timestamptz)",
        )
        .bind(org).bind(unit).bind(interview).bind(id).bind(number)
        .bind(self.now.to_string()).bind(deadline.to_string())
        .execute(self.tx.conn()).await?;
        sqlx::query(
            "INSERT INTO interview_turns
             (organization_id,business_unit_id,attempt_id,id,seq,kind,question_id,text,start_ms,end_ms,created_at)
             VALUES ($1,$2,$3,$4,1,'question',$5,$6,0,0,$7::text::timestamptz)",
        )
        .bind(org).bind(unit).bind(id).bind(Uuid::new_v4()).bind(question.question_id.to_string())
        .bind(&question.text).bind(self.now.to_string()).execute(self.tx.conn()).await?;
        crate::talent::queue::enqueue(
            self.tx.conn(),
            ATTEMPT_DEADLINE_JOB,
            &AttemptDeadline {
                organization_id: org,
                business_unit_id: unit,
                interview_id: interview,
                attempt_id: id,
            },
            duration + GRACE,
        )
        .await?;
        let now = self.now.to_string();
        self.commit().await?;
        Ok(Attempt {
            id,
            number: number as u16,
            mode: AttemptMode::Practice,
            status: AttemptStatus::InProgress,
            started_at: now.clone(),
            server_now: now,
            deadline_at: deadline.to_string(),
            question: Some(question),
            answered: 0,
            total: 1,
        })
    }

    pub(super) async fn current_attempt(&mut self) -> Result<Option<Attempt>, Error> {
        let Some(id) = self.active else {
            return Ok(None);
        };
        let row: Option<(i16, i64, i64, String, String)> = sqlx::query_as(&tenant_sql(
            "SELECT a.number, (extract(epoch FROM a.started_at)*1000000)::bigint, (extract(epoch FROM a.deadline_at)*1000000)::bigint,
                    t.question_id,t.text FROM interview_attempts a
             JOIN interview_turns t ON t.organization_id = a.organization_id
              AND t.business_unit_id = a.business_unit_id AND t.attempt_id = a.id AND t.seq = 1
             WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2
              AND a.interview_id = $3 AND a.id = $4 AND a.mode = 'practice'",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(self.link.interview.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(self.tx.conn())
        .await?;
        let Some((number, started_at, deadline_at, question_id, text)) = row else {
            return Ok(None);
        };
        Ok(Some(Attempt {
            id: id.as_uuid(),
            number: number as u16,
            mode: AttemptMode::Practice,
            status: AttemptStatus::InProgress,
            started_at: Timestamp::from_microsecond(started_at)
                .map_err(|_| Error::Unavailable)?
                .to_string(),
            deadline_at: Timestamp::from_microsecond(deadline_at)
                .map_err(|_| Error::Unavailable)?
                .to_string(),
            server_now: self.now.to_string(),
            question: Some(Question {
                question_id: question_id.parse().map_err(|_| Error::Unavailable)?,
                kind: QuestionKind::Question,
                text,
            }),
            answered: 0,
            total: 1,
        }))
    }
}
