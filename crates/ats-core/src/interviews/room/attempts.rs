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
        let locale = crate::country_packs::NoticeLocale::parse(&self.state.locale)
            .ok_or(Error::Unavailable)?;
        let country = staff::unit_country(&mut self.tx, self.link.unit).await?;
        let pack = crate::country_packs::CountryPackRegistry::for_country(country);
        let question = Question {
            question_id: Uuid::new_v4(),
            kind: QuestionKind::Question,
            text: pack.practice_question(locale).to_owned(),
        };
        let attempt = self.start(AttemptMode::Practice, Some(question)).await?;
        self.commit().await?;
        Ok(attempt)
    }

    pub async fn locale_country(&mut self) -> Result<crate::country_packs::CountryCode, Error> {
        if let Some(country) = self.candidate.country {
            return Ok(country);
        }
        staff::unit_country(&mut self.tx, self.link.unit).await
    }

    pub fn locale(&self) -> &str {
        &self.state.locale
    }

    pub async fn start_official(&mut self) -> Result<Attempt, Error> {
        if self.status() == InterviewStatus::Incomplete {
            return Err(Error::AttemptsExhausted {
                mode: AttemptMode::Official,
                limit: self.state.max_official_attempts as u16,
            });
        }
        self.require_start()?;
        if self.state.official_attempts_used >= self.state.max_official_attempts {
            return Err(Error::AttemptsExhausted {
                mode: AttemptMode::Official,
                limit: self.state.max_official_attempts as u16,
            });
        }
        let attempt = self.start(AttemptMode::Official, None).await?;
        self.active = Some(InterviewAttemptId::from_uuid(attempt.id));
        self.state.official_attempts_used += 1;
        self.state.status = Json(InterviewStatus::InProgress);
        Ok(attempt)
    }

    async fn start(
        &mut self,
        mode: AttemptMode,
        question: Option<Question>,
    ) -> Result<Attempt, Error> {
        let official = matches!(mode, AttemptMode::Official);
        let (number, total, label) = if official {
            (
                self.state.official_attempts_used + 1,
                self.question_count(),
                "official",
            )
        } else {
            (self.state.practice_attempts_used + 1, 1, "practice")
        };
        let duration = Duration::from_secs(if official {
            120 + 240 * u64::from(total)
        } else {
            120
        });
        let deadline = self
            .now
            .checked_add(duration)
            .map_err(|_| Error::Unavailable)?;
        let id = Uuid::new_v4();
        let org = self.link.org.as_uuid();
        let unit = self.link.unit.as_uuid();
        let interview = self.link.interview.as_uuid();
        sqlx::query(&tenant_sql(
            "UPDATE interviews SET practice_attempts_used = practice_attempts_used + CASE WHEN $4 THEN 0 ELSE 1 END,
             official_attempts_used = official_attempts_used + CASE WHEN $4 THEN 1 ELSE 0 END,
             status = CASE WHEN $4 THEN 'in_progress' ELSE status END
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(org).bind(unit).bind(interview).bind(official).execute(self.tx.conn()).await?;
        sqlx::query(
            "INSERT INTO interview_attempts
             (organization_id,business_unit_id,interview_id,id,mode,number,status,started_at,deadline_at)
             VALUES ($1,$2,$3,$4,$5,$6,'in_progress',$7::text::timestamptz,$8::text::timestamptz)",
        )
        .bind(org).bind(unit).bind(interview).bind(id).bind(label).bind(number)
        .bind(self.now.to_string()).bind(deadline.to_string())
        .execute(self.tx.conn()).await?;
        if let Some(question) = &question {
            self.first_question(id, question).await?;
        }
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
        let actor = crate::privacy::audit::Actor::Candidate(self.link.candidate);
        self.audit(
            actor,
            crate::privacy::audit::AuditEvent::InterviewAttemptStarted {
                interview_id: self.link.interview,
                attempt_id: InterviewAttemptId::from_uuid(id),
                mode: mode.as_str(),
                number: number as u16,
            },
        )
        .await?;
        let now = self.now.to_string();
        Ok(Attempt {
            id,
            number: number as u16,
            mode,
            status: AttemptStatus::InProgress,
            started_at: now.clone(),
            server_now: now,
            deadline_at: deadline.to_string(),
            question,
            answered: 0,
            total,
        })
    }

    async fn first_question(&mut self, id: Uuid, question: &Question) -> Result<(), Error> {
        let org = self.link.org.as_uuid();
        let unit = self.link.unit.as_uuid();
        sqlx::query(
            "INSERT INTO interview_turns
             (organization_id,business_unit_id,attempt_id,id,seq,kind,question_id,text,start_ms,end_ms,created_at)
             VALUES ($1,$2,$3,$4,1,'question',$5,$6,0,0,$7::text::timestamptz)",
        )
        .bind(org).bind(unit).bind(id).bind(Uuid::new_v4()).bind(question.question_id.to_string())
        .bind(&question.text).bind(self.now.to_string()).execute(self.tx.conn()).await?;
        Ok(())
    }

    pub async fn store_plan(
        mut self,
        id: InterviewAttemptId,
        plan: serde_json::Value,
        question: Question,
    ) -> Result<Attempt, Error> {
        self.require_active(id)?;
        if plan
            .as_array()
            .is_none_or(|items| items.len() != usize::from(self.question_count()))
        {
            return Err(Error::Unavailable);
        }
        let result = sqlx::query(&tenant_sql(
            "UPDATE interview_attempts SET plan=$4 WHERE /*tenant*/organization_id=$1
             AND business_unit_id=$2 AND id=$3 AND mode='official' AND plan IS NULL",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(id.as_uuid())
        .bind(Json(plan))
        .execute(self.tx.conn())
        .await?;
        if result.rows_affected() != 1 {
            return Err(Error::StateConflict);
        }
        self.first_question(id.as_uuid(), &question).await?;
        let attempt = self.current_attempt().await?.ok_or(Error::StateConflict)?;
        self.commit().await?;
        Ok(attempt)
    }

    pub(super) async fn current_attempt(&mut self) -> Result<Option<Attempt>, Error> {
        match self.active {
            Some(id) => self.attempt_view(id).await.map(Some),
            None => Ok(None),
        }
    }

    /// An attempt as the candidate sees it. One that ended asks nothing.
    pub(super) async fn attempt_view(&mut self, id: InterviewAttemptId) -> Result<Attempt, Error> {
        #[derive(sqlx::FromRow)]
        struct Snapshot {
            number: i16,
            mode: Json<AttemptMode>,
            status: Json<AttemptStatus>,
            started: i64,
            deadline: i64,
            answered: i64,
            question_id: Option<String>,
            kind: Option<Json<QuestionKind>>,
            text: Option<String>,
        }
        let row: Snapshot = sqlx::query_as(&tenant_sql(
            "SELECT a.number, to_jsonb(a.mode) AS mode, to_jsonb(a.status) AS status, (extract(epoch FROM a.started_at)*1000000)::bigint AS started,
             (extract(epoch FROM a.deadline_at)*1000000)::bigint AS deadline,
             t.question_id, to_jsonb(t.kind) AS kind,t.text,
             (SELECT count(DISTINCT ans.question_id) FROM interview_turns ans WHERE ans.organization_id=a.organization_id
               AND ans.business_unit_id=a.business_unit_id AND ans.attempt_id=a.id
               AND ans.kind='answer' AND ans.text <> ''
               AND (a.plan IS NULL OR a.plan @> jsonb_build_array(jsonb_build_object('question_id', ans.question_id)))) AS answered
             FROM interview_attempts a
             LEFT JOIN LATERAL (SELECT question_id, kind, text FROM interview_turns
               WHERE organization_id=a.organization_id AND business_unit_id=a.business_unit_id
               AND attempt_id=a.id AND kind IN ('question','follow_up') ORDER BY seq DESC LIMIT 1) t ON true
             WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2
              AND a.interview_id = $3 AND a.id = $4",
        ))
        .bind(self.link.org.as_uuid()).bind(self.link.unit.as_uuid())
        .bind(self.link.interview.as_uuid()).bind(id.as_uuid()).fetch_one(self.tx.conn()).await?;
        let open = matches!(row.status.0, AttemptStatus::InProgress);
        let question = match (row.question_id, row.kind, row.text) {
            (Some(id), Some(kind), Some(text)) => Some(Question {
                question_id: id.parse().map_err(|_| Error::Unavailable)?,
                kind: kind.0,
                text,
            }),
            _ => None,
        };
        Ok(Attempt {
            id: id.as_uuid(),
            number: row.number as u16,
            mode: row.mode.0,
            status: row.status.0,
            started_at: repo::from_micros(row.started).to_string(),
            deadline_at: repo::from_micros(row.deadline).to_string(),
            server_now: self.now.to_string(),
            question: question.filter(|_| open),
            answered: row.answered as u16,
            total: if matches!(row.mode.0, AttemptMode::Practice) {
                1
            } else {
                self.question_count()
            },
        })
    }
}
