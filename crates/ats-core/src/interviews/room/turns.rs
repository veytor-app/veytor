//! One answer of the turn loop (interviews spec §6.5): claimed before the provider calls, and
//! committed only against that claim. No provider call holds these locks.
use super::*;
use crate::{
    ai::{AttemptCheck, AttemptRefusal, BoxFuture, CandidateCompletion, Label, Transcript},
    country_packs::CountryCode,
    extensions::interviewer::{Answer, AttemptMode, Question, QuestionKind},
    privacy::{
        ai_audit,
        ai_inputs::{self, CandidateAiInput},
        guard::ConsentTicket,
    },
};
use std::time::Duration;

const MAX_CLAIMS: i16 = 3;
const MAX_TURN_CHARS: usize = 20_000;

/// What the room reports about one answer clip.
#[derive(Clone, Copy)]
pub struct TurnInput {
    pub client_turn_id: Uuid,
    pub question_id: Uuid,
    pub start_ms: u32,
    pub end_ms: u32,
}

pub enum Claimed {
    /// The same client turn was already committed: its result, with no provider call.
    Stored(Box<Answer>),
    New(Box<TurnClaim>),
}

/// A claimed turn and what its provider calls read. The texts are candidate data.
pub struct TurnClaim {
    row: Uuid,
    count: i16,
    seq: i16,
    start_ms: i32,
    end_ms: i32,
    question_id: String,
    attempt: InterviewAttemptId,
    pub mode: AttemptMode,
    /// The attempt's number in its mode, from 1.
    pub attempt_number: u16,
    /// The number of this answer in its attempt, from 1. A new claim of the turn repeats it.
    pub answer_number: u16,
    /// The question that the answer is for, as the candidate read it.
    pub question: String,
    pub follow_up_asked: bool,
    pub job_title: String,
    pub locale: String,
    pub country: CountryCode,
    pub ticket: ConsentTicket,
    pub check: TurnCheck,
}

impl TurnClaim {
    pub fn turn_id(&self) -> Uuid {
        self.row
    }
}

/// Refuses every outbound call once the claim no longer stands.
pub struct TurnCheck {
    link: RoomLink,
    attempt: InterviewAttemptId,
    row: Uuid,
    count: i16,
}

impl AttemptCheck for TurnCheck {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            let valid: bool = sqlx::query_scalar(&tenant_sql(
                "SELECT EXISTS (SELECT 1 FROM interviews i JOIN interview_attempts a
                 ON a.organization_id=i.organization_id AND a.business_unit_id=i.business_unit_id
                  AND a.interview_id=i.id
                 JOIN interview_turns t ON t.organization_id=a.organization_id
                  AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id
                 WHERE /*tenant*/i.organization_id=$1 AND i.business_unit_id=$2 AND i.id=$3
                  AND i.link_version=$4 AND i.status IN ('invited','in_progress')
                  AND a.id=$5 AND a.status='in_progress' AND t.id=$6 AND t.claim_count=$7)",
            ))
            .bind(proof.organization_id().as_uuid())
            .bind(proof.business_unit_id().as_uuid())
            .bind(self.link.interview.as_uuid())
            .bind(self.link.version)
            .bind(self.attempt.as_uuid())
            .bind(self.row)
            .bind(self.count)
            .fetch_one(tx.conn())
            .await
            .map_err(|error| AttemptRefusal::Unavailable(error.into()))?;
            if valid {
                Ok(())
            } else {
                Err(AttemptRefusal::Refused("room no longer accepts this turn"))
            }
        })
    }
}

#[derive(sqlx::FromRow)]
struct TurnRow {
    id: Uuid,
    seq: i16,
    question_id: String,
    text: String,
    start_ms: i32,
    end_ms: i32,
    claim_count: i16,
    /// `None` once the turn is committed.
    claim_expires: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Asked {
    seq: i16,
    question_id: String,
    kind: Json<QuestionKind>,
    text: String,
}

impl Asked {
    fn question(self) -> Result<Question, Error> {
        Ok(Question {
            question_id: self.question_id.parse().map_err(|_| Error::Unavailable)?,
            kind: self.kind.0,
            text: self.text,
        })
    }
}

impl LockedRoom {
    /// Claims the turn for `timeout` and commits. The receipt time of the clip decides
    /// whether it is still in time.
    pub async fn claim_turn(
        mut self,
        attempt: InterviewAttemptId,
        input: TurnInput,
        received: Timestamp,
        timeout: Duration,
    ) -> Result<Claimed, Error> {
        let stored: Option<TurnRow> = sqlx::query_as(&tenant_sql(
            "SELECT id,seq,question_id,text,start_ms,end_ms,claim_count,
             (extract(epoch FROM claim_expires_at)*1000000)::bigint AS claim_expires
             FROM interview_turns WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2
              AND attempt_id=$3 AND client_turn_id=$4",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(attempt.as_uuid())
        .bind(input.client_turn_id)
        .fetch_optional(self.tx.conn())
        .await?;
        if let Some(turn) = &stored {
            let Some(expires) = turn.claim_expires else {
                self.require_consent()?;
                let answer = self.stored_answer(attempt, turn).await?;
                self.commit().await?;
                return Ok(Claimed::Stored(Box::new(answer)));
            };
            let left = repo::from_micros(expires).duration_since(self.now);
            if left.is_positive() {
                return Err(Error::TurnClaimed(left.unsigned_abs()));
            }
        }
        let mut room = self.admit_answer(attempt, received).await?;
        let expires = room
            .now
            .checked_add(timeout)
            .map_err(|_| Error::Unavailable)?;
        let turn = match stored {
            Some(turn) if turn.claim_count >= MAX_CLAIMS => return Err(Error::StateConflict),
            Some(mut turn) => {
                room.require_no_overlap(attempt, turn.seq, turn.start_ms, turn.end_ms)
                    .await?;
                turn.claim_count += 1;
                sqlx::query(&tenant_sql(
                    "UPDATE interview_turns SET claim_count=$4,
                     claim_expires_at=$5::text::timestamptz
                     WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3",
                ))
                .bind(room.link.org.as_uuid())
                .bind(room.link.unit.as_uuid())
                .bind(turn.id)
                .bind(turn.claim_count)
                .bind(expires.to_string())
                .execute(room.tx.conn())
                .await?;
                turn
            }
            None => room.insert_turn(attempt, input, expires).await?,
        };
        let claim = room.read_claim(attempt, turn).await?;
        room.commit().await?;
        Ok(Claimed::New(Box::new(claim)))
    }

    async fn insert_turn(
        &mut self,
        attempt: InterviewAttemptId,
        input: TurnInput,
        expires: Timestamp,
    ) -> Result<TurnRow, Error> {
        let question_id = input.question_id.to_string();
        let (asked, seq, previous_end, length): (bool, i16, i32, i64) =
            sqlx::query_as(&tenant_sql(
                "SELECT EXISTS (SELECT 1 FROM interview_turns t WHERE t.organization_id=a.organization_id
                   AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id
                   AND t.kind <> 'answer' AND t.question_id=$4),
                 (SELECT coalesce(max(seq),0)+1 FROM interview_turns t
                   WHERE t.organization_id=a.organization_id
                   AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id)::smallint,
                 (SELECT coalesce(max(end_ms),0) FROM interview_turns t
                   WHERE t.organization_id=a.organization_id
                   AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id
                   AND t.kind='answer' AND (t.claim_expires_at IS NULL
                     OR t.claim_expires_at > $5::text::timestamptz)),
                 (extract(epoch FROM a.deadline_at - a.started_at)*1000)::bigint
                 FROM interview_attempts a
                 WHERE /*tenant*/a.organization_id=$1 AND a.business_unit_id=$2 AND a.id=$3",
            ))
            .bind(self.link.org.as_uuid())
            .bind(self.link.unit.as_uuid())
            .bind(attempt.as_uuid())
            .bind(&question_id)
            .bind(self.now.to_string())
            .fetch_one(self.tx.conn())
            .await?;
        if !asked {
            return Err(Error::StateConflict);
        }
        // The timeline only moves forward, and ends before the deadline.
        let invalid = || Error::InvalidMedia("media.invalid_offsets");
        let start_ms = i32::try_from(input.start_ms).map_err(|_| invalid())?;
        let end_ms = i32::try_from(input.end_ms).map_err(|_| invalid())?;
        if start_ms < previous_end || end_ms <= start_ms || i64::from(end_ms) > length {
            return Err(invalid());
        }
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO interview_turns
             (organization_id,business_unit_id,attempt_id,id,seq,kind,question_id,client_turn_id,
              text,start_ms,end_ms,created_at,claim_count,claim_expires_at)
             VALUES ($1,$2,$3,$4,$5,'answer',$6,$7,'',$8,$9,$10::text::timestamptz,1,
              $11::text::timestamptz)",
        )
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(attempt.as_uuid())
        .bind(id)
        .bind(seq)
        .bind(&question_id)
        .bind(input.client_turn_id)
        .bind(start_ms)
        .bind(end_ms)
        .bind(self.now.to_string())
        .bind(expires.to_string())
        .execute(self.tx.conn())
        .await?;
        Ok(TurnRow {
            id,
            seq,
            question_id,
            text: String::new(),
            start_ms,
            end_ms,
            claim_count: 1,
            claim_expires: None,
        })
    }

    /// A claim that expired holds no time, so another answer may have taken its range: a later
    /// one that starts before this turn ends, or an earlier one that ends after it starts. Such
    /// a turn is neither claimed again nor committed: the timeline only moves forward.
    async fn require_no_overlap(
        &mut self,
        attempt: InterviewAttemptId,
        seq: i16,
        start_ms: i32,
        end_ms: i32,
    ) -> Result<(), Error> {
        let overlaps: bool = sqlx::query_scalar(&tenant_sql(
            "SELECT EXISTS (SELECT 1 FROM interview_turns
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND attempt_id=$3
              AND kind='answer' AND ((seq > $4 AND start_ms < $5) OR (seq < $4 AND end_ms > $7))
              AND (claim_expires_at IS NULL OR claim_expires_at > $6::text::timestamptz))",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(attempt.as_uuid())
        .bind(seq)
        .bind(end_ms)
        .bind(self.now.to_string())
        .bind(start_ms)
        .fetch_one(self.tx.conn())
        .await?;
        if overlaps {
            return Err(Error::StateConflict);
        }
        Ok(())
    }

    async fn read_claim(
        &mut self,
        attempt: InterviewAttemptId,
        turn: TurnRow,
    ) -> Result<TurnClaim, Error> {
        let (mode, attempt_number, answer_number, question, follow_up_asked): (
            Json<AttemptMode>,
            i16,
            i64,
            String,
            bool,
        ) = sqlx::query_as(&tenant_sql(
            "SELECT to_jsonb(a.mode), a.number,
             (SELECT count(*) FROM interview_turns t WHERE t.organization_id=a.organization_id
               AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id
               AND t.kind='answer' AND t.seq <= $4),
             (SELECT text FROM interview_turns t WHERE t.organization_id=a.organization_id
               AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id
               AND t.kind <> 'answer' AND t.question_id=$5 AND t.seq < $4
               ORDER BY t.seq DESC LIMIT 1),
             EXISTS (SELECT 1 FROM interview_turns t WHERE t.organization_id=a.organization_id
               AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id
               AND t.kind='follow_up' AND t.question_id=$5)
             FROM interview_attempts a
             WHERE /*tenant*/a.organization_id=$1 AND a.business_unit_id=$2 AND a.id=$3",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(attempt.as_uuid())
        .bind(turn.seq)
        .bind(&turn.question_id)
        .fetch_one(self.tx.conn())
        .await?;
        let job_title = self.job_content().await?.title;
        let country = self.locale_country().await?;
        let ticket = self.require_consent()?.ticket();
        Ok(TurnClaim {
            row: turn.id,
            count: turn.claim_count,
            seq: turn.seq,
            start_ms: turn.start_ms,
            end_ms: turn.end_ms,
            question_id: turn.question_id,
            attempt,
            mode: mode.0,
            attempt_number: attempt_number as u16,
            answer_number: answer_number as u16,
            question,
            follow_up_asked,
            job_title,
            locale: self.state.locale.clone(),
            country,
            ticket,
            check: TurnCheck {
                link: self.link,
                attempt,
                row: turn.id,
                count: turn.claim_count,
            },
        })
    }

    /// The untrusted inputs of the next-step call, under the consent of this lock.
    pub fn turn_inputs(
        &mut self,
        claim: &TurnClaim,
        texts: [(Label, String); 2],
    ) -> Result<Vec<CandidateAiInput>, Error> {
        self.require_active(claim.attempt)?;
        let proof = self.consent.as_ref().ok_or(Error::ConsentRequired)?;
        texts
            .into_iter()
            .map(|(label, text)| {
                ai_inputs::interview_input(&mut self.tx, proof, label, text)
                    .map_err(|_| Error::Unavailable)
            })
            .collect()
    }

    /// Writes what was heard and the next step against the claim, and commits. The last
    /// answer completes the attempt in the same transaction.
    pub async fn commit_turn<T>(
        mut self,
        claim: &TurnClaim,
        heard: &CandidateCompletion<Transcript>,
        next: Option<(&CandidateCompletion<T>, &'static str)>,
        follow_up: Option<&str>,
    ) -> Result<Answer, Error> {
        if !self.require_active(claim.attempt)?.matches(&claim.ticket) {
            return Err(Error::StateConflict);
        }
        self.require_no_overlap(claim.attempt, claim.seq, claim.start_ms, claim.end_ms)
            .await?;
        let text: String = heard
            .value
            .text
            .trim()
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(MAX_TURN_CHARS)
            .collect();
        let updated = sqlx::query(&tenant_sql(
            "UPDATE interview_turns SET text=$5, claim_expires_at=NULL
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3
              AND claim_count=$4 AND claim_expires_at IS NOT NULL",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(claim.row)
        .bind(claim.count)
        .bind(&text)
        .execute(self.tx.conn())
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::StateConflict);
        }
        self.audit_turn(claim, heard, "interviews.turn_transcription", "v1")
            .await?;
        if let Some((completion, prompt_version)) = next {
            self.audit_turn(claim, completion, "interviews.next_step", prompt_version)
                .await?;
        }
        // A question that another turn added after this claim is what the candidate answers
        // next, so this one adds none.
        let latest = self.latest_question(claim.attempt).await?;
        let current =
            !text.is_empty() && latest.seq < claim.seq && latest.question_id == claim.question_id;
        if current && matches!(claim.mode, AttemptMode::Official) {
            self.ask_next(claim, follow_up).await?;
        }
        let mut attempt = self.attempt_view(claim.attempt).await?;
        let completed = !text.is_empty() && self.all_answered(claim.attempt, &attempt).await?;
        if completed {
            let actor = crate::privacy::audit::Actor::Candidate(self.link.candidate);
            attempt = self
                .finalize(claim.attempt, Finish::Completed, actor)
                .await?;
        }
        let next = attempt.question.as_ref().map(|q| Question {
            question_id: q.question_id,
            kind: match q.kind {
                QuestionKind::Question => QuestionKind::Question,
                QuestionKind::FollowUp => QuestionKind::FollowUp,
            },
            text: q.text.clone(),
        });
        self.commit().await?;
        Ok(Answer {
            heard: text,
            next,
            attempt,
        })
    }

    /// Ends the claim of a turn whose provider call failed, so that the room may send it
    /// again, and commits.
    pub async fn release_turn(mut self, claim: &TurnClaim) -> Result<(), Error> {
        self.require_active(claim.attempt)?;
        sqlx::query(&tenant_sql(
            "UPDATE interview_turns SET claim_expires_at=$5::text::timestamptz
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3
              AND claim_count=$4 AND claim_expires_at IS NOT NULL",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(claim.row)
        .bind(claim.count)
        .bind(self.now.to_string())
        .execute(self.tx.conn())
        .await?;
        self.commit().await
    }

    async fn audit_turn<T>(
        &mut self,
        claim: &TurnClaim,
        completion: &CandidateCompletion<T>,
        feature: &'static str,
        prompt_version: &'static str,
    ) -> Result<(), Error> {
        let proof = self.consent.as_ref().ok_or(Error::ConsentRequired)?;
        ai_audit::append(
            &mut self.tx,
            proof,
            ai_audit::NewAiAuditEntry {
                completion,
                feature,
                prompt_version,
                weights: &ai_audit::Weights::default(),
                outcome: &serde_json::json!({
                    "interview_id": self.link.interview.as_uuid(),
                    "attempt_id": claim.attempt.as_uuid(),
                    "turn_id": claim.row,
                    "end_ms": claim.end_ms,
                }),
            },
            self.now,
        )
        .await
        .map_err(|_| Error::Unavailable)?;
        Ok(())
    }

    async fn latest_question(&mut self, attempt: InterviewAttemptId) -> Result<Asked, Error> {
        Ok(sqlx::query_as(&tenant_sql(
            "SELECT seq,question_id,to_jsonb(kind) AS kind,text FROM interview_turns
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND attempt_id=$3
              AND kind <> 'answer' ORDER BY seq DESC LIMIT 1",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(attempt.as_uuid())
        .fetch_one(self.tx.conn())
        .await?)
    }

    /// The follow-up, at most one for each planned question, or the next planned question.
    /// After the last one there is nothing to add.
    async fn ask_next(&mut self, claim: &TurnClaim, follow_up: Option<&str>) -> Result<(), Error> {
        let asked: bool = sqlx::query_scalar(&tenant_sql(
            "SELECT EXISTS (SELECT 1 FROM interview_turns
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND attempt_id=$3
              AND kind='follow_up' AND question_id=$4)",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(claim.attempt.as_uuid())
        .bind(&claim.question_id)
        .fetch_one(self.tx.conn())
        .await?;
        let (kind, question_id, text) = match follow_up.filter(|_| !asked) {
            Some(text) => ("follow_up", claim.question_id.clone(), text.to_owned()),
            None => {
                let planned: Option<(String, String)> = sqlx::query_as(&tenant_sql(
                    "SELECT q.item->>'question_id', q.item->>'text'
                     FROM interview_attempts a,
                      jsonb_array_elements(a.plan) WITH ORDINALITY q(item, position)
                     WHERE /*tenant*/a.organization_id=$1 AND a.business_unit_id=$2 AND a.id=$3
                      AND NOT EXISTS (SELECT 1 FROM interview_turns t
                        WHERE t.organization_id=a.organization_id
                         AND t.business_unit_id=a.business_unit_id AND t.attempt_id=a.id
                         AND t.question_id=q.item->>'question_id')
                     ORDER BY q.position LIMIT 1",
                ))
                .bind(self.link.org.as_uuid())
                .bind(self.link.unit.as_uuid())
                .bind(claim.attempt.as_uuid())
                .fetch_optional(self.tx.conn())
                .await?;
                let Some((question_id, text)) = planned else {
                    return Ok(());
                };
                ("question", question_id, text)
            }
        };
        sqlx::query(
            "INSERT INTO interview_turns
             (organization_id,business_unit_id,attempt_id,id,seq,kind,question_id,text,
              start_ms,end_ms,created_at)
             SELECT $1,$2,$3,$4,max(seq)+1,$5,$6,$7,$8,$8,$9::text::timestamptz
             FROM interview_turns WHERE organization_id=$1 AND business_unit_id=$2
              AND attempt_id=$3",
        )
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(claim.attempt.as_uuid())
        .bind(Uuid::new_v4())
        .bind(kind)
        .bind(question_id)
        .bind(text)
        .bind(claim.end_ms)
        .bind(self.now.to_string())
        .execute(self.tx.conn())
        .await?;
        Ok(())
    }

    /// The result of a committed turn: the first question that followed it.
    async fn stored_answer(
        &mut self,
        attempt: InterviewAttemptId,
        turn: &TurnRow,
    ) -> Result<Answer, Error> {
        let view = self.attempt_view(attempt).await?;
        let next = if self.active == Some(attempt) {
            let following: Option<Asked> = sqlx::query_as(&tenant_sql(
                "SELECT seq,question_id,to_jsonb(kind) AS kind,text FROM interview_turns
                 WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND attempt_id=$3
                  AND kind <> 'answer' AND seq > $4 ORDER BY seq LIMIT 1",
            ))
            .bind(self.link.org.as_uuid())
            .bind(self.link.unit.as_uuid())
            .bind(attempt.as_uuid())
            .bind(turn.seq)
            .fetch_optional(self.tx.conn())
            .await?;
            match following {
                Some(question) => Some(question),
                None => Some(self.latest_question(attempt).await?),
            }
            .map(Asked::question)
            .transpose()?
        } else {
            None
        };
        Ok(Answer {
            heard: turn.text.clone(),
            next,
            attempt: view,
        })
    }
}
