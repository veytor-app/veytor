use super::*;
use crate::{
    ai::{AttemptCheck, AttemptRefusal, BoxFuture, CandidateCompletion, Label},
    candidates::identity::DigestKeys,
    jobs::JobContent,
    privacy::{
        ai_audit,
        ai_inputs::{self, CandidateAiInput},
        guard::ConsentTicket,
    },
    resumes::ParsedProfile,
};

/// No name, location, contact details or raw resume text can enter this prompt.
#[derive(serde::Serialize)]
pub struct Anchors {
    pub positions: Vec<String>,
    pub skills: Vec<String>,
}

pub struct PlanInput {
    pub job: JobContent,
    pub anchors: Option<Anchors>,
    pub ticket: ConsentTicket,
    pub inputs: Vec<CandidateAiInput>,
    pub check: PlanCheck,
}

pub struct PlanCheck {
    link: RoomLink,
    attempt: InterviewAttemptId,
    scoring: Option<ConsentTicket>,
}

impl AttemptCheck for PlanCheck {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            let link = self.link;
            let valid: bool = sqlx::query_scalar(&tenant_sql(
                "SELECT EXISTS (SELECT 1 FROM interviews i JOIN interview_attempts a
                 ON a.organization_id=i.organization_id AND a.business_unit_id=i.business_unit_id AND a.interview_id=i.id
                 WHERE /*tenant*/i.organization_id=$1 AND i.business_unit_id=$2 AND i.id=$3 AND i.link_version=$4
                 AND i.candidate_id=$5 AND i.status='in_progress' AND a.id=$6 AND a.status='in_progress'
                 AND a.plan IS NULL AND i.expires_at > clock_timestamp())",
            ))
            .bind(proof.organization_id().as_uuid()).bind(proof.business_unit_id().as_uuid())
            .bind(link.interview.as_uuid()).bind(link.version).bind(proof.candidate_id().as_uuid())
            .bind(self.attempt.as_uuid()).fetch_one(tx.conn()).await
            .map_err(|e| AttemptRefusal::Unavailable(e.into()))?;
            if !valid {
                return Err(AttemptRefusal::Refused("room no longer accepts a plan"));
            }
            if let Some(ticket) = &self.scoring {
                let now = database_now(tx)
                    .await
                    .map_err(|_| AttemptRefusal::Refused("clock unavailable"))?;
                let grant =
                    require_active_consent(tx, link.unit, link.candidate, Purpose::AiScoring, now)
                        .await;
                if !grant.is_ok_and(|proof| proof.matches(ticket)) {
                    return Err(AttemptRefusal::Refused("scoring consent changed"));
                }
            }
            Ok(())
        })
    }
}

impl LockedRoom {
    pub async fn plan_input(
        &mut self,
        id: InterviewAttemptId,
        keys: &DigestKeys,
    ) -> Result<PlanInput, Error> {
        self.require_active(id)?;
        let job = self.job_content().await?;
        let mut inputs = Vec::new();
        let mut scoring = None;
        let mut anchors = None;
        let recording = self.consent.as_ref().ok_or(Error::ConsentRequired)?;
        if !job.requirements.criteria.is_empty() {
            let criteria = serde_json::to_string(&job.requirements.criteria)
                .map_err(|_| Error::Unavailable)?;
            inputs.push(
                ai_inputs::interview_input(
                    &mut self.tx,
                    recording,
                    Label::new("criteria").expect("fixed label"),
                    criteria,
                )
                .map_err(|_| Error::Unavailable)?,
            );
            let proof = match require_active_consent(
                &mut self.tx,
                self.link.unit,
                self.link.candidate,
                Purpose::AiScoring,
                self.now,
            )
            .await
            {
                Ok(proof) => Some(proof),
                Err(ConsentError::NoActiveConsent { .. }) => None,
                Err(_) => return Err(Error::Unavailable),
            };
            if let Some(proof) = proof {
                let subjects = crate::fit::read::subjects(
                    &mut self.tx,
                    keys,
                    self.link.unit,
                    &[self.link.application.as_uuid()],
                    self.now,
                )
                .await?;
                if let Some((parse, grant)) = subjects
                    .first()
                    .and_then(|s| s.eligible())
                    .filter(|(_, grant)| *grant == proof.consent_id().as_uuid())
                {
                    let Json(profile): Json<ParsedProfile> = sqlx::query_scalar(&tenant_sql(
                        "SELECT parsed_profile_json FROM resume_parses
                         WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND candidate_id=$3
                         AND id=$4 AND consent_grant_id=$5 AND status='succeeded'",
                    )).bind(self.link.org.as_uuid()).bind(self.link.unit.as_uuid()).bind(self.link.candidate.as_uuid())
                    .bind(parse).bind(grant).fetch_one(self.tx.conn()).await?;
                    let selected = Anchors {
                        positions: profile.positions.into_iter().map(|p| p.title).collect(),
                        skills: profile.skills.into_iter().map(|s| s.name).collect(),
                    };
                    let text = serde_json::to_string(&selected).map_err(|_| Error::Unavailable)?;
                    inputs.push(
                        ai_inputs::interview_input(
                            &mut self.tx,
                            recording,
                            Label::new("anchors").expect("fixed label"),
                            text,
                        )
                        .map_err(|_| Error::Unavailable)?,
                    );
                    anchors = Some(selected);
                    scoring = Some(proof.ticket());
                }
            }
        }
        Ok(PlanInput {
            job,
            anchors,
            ticket: recording.ticket(),
            inputs,
            check: PlanCheck {
                link: self.link,
                attempt: id,
                scoring,
            },
        })
    }

    /// Whether the provider's result may be used. An invitation that expired
    /// during the call does not end the attempt it started: the result is
    /// discarded and the caller plans from the criteria alone.
    pub async fn recheck_plan<T>(
        &mut self,
        check: &PlanCheck,
        ticket: &ConsentTicket,
        completion: Option<&CandidateCompletion<T>>,
    ) -> Result<bool, Error> {
        let proof = self.require_active(check.attempt)?;
        if self.link.version != check.link.version || self.link.interview != check.link.interview {
            return Err(Error::InvalidToken);
        }
        let matches = proof.matches(ticket);
        let deadline = repo::from_micros(self.deadline_micros(check.attempt).await?);
        if !matches || self.now >= deadline {
            return Err(Error::StateConflict);
        }
        let expired = self.now >= self.expires_at();
        let proof = self.consent.as_ref().ok_or(Error::ConsentRequired)?;
        if let Some(completion) = completion {
            ai_audit::append(&mut self.tx,proof,ai_audit::NewAiAuditEntry {
                completion, feature:"interviews.question_plan", prompt_version:"v1",
                weights:&ai_audit::Weights::default(),
                outcome:&serde_json::json!({"interview_id":self.link.interview.as_uuid(), "attempt_id":check.attempt.as_uuid(), "question_count":self.state.question_count}),
            },self.now).await.map_err(|_| Error::Unavailable)?;
        }
        if expired {
            return Ok(false);
        }
        if let Some(ticket) = &check.scoring {
            return match require_active_consent(
                &mut self.tx,
                self.link.unit,
                self.link.candidate,
                Purpose::AiScoring,
                self.now,
            )
            .await
            {
                Ok(proof) => Ok(proof.matches(ticket)),
                Err(ConsentError::NoActiveConsent { .. }) => Ok(false),
                Err(_) => Err(Error::Unavailable),
            };
        }
        Ok(true)
    }
}
