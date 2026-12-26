//! `explain_application_fit_job` (resume matching spec §7.7; ADR 0016 A3 and A6).
//!
//! The job reads that a current evaluation exists and never writes one. It calls the provider
//! under no lock, and the committing transaction stores the explanation only when the input hash
//! is still the one the call was made from.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use jiff::Timestamp;
use sqlx::Row;
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;

use super::{FINALIZE_TRIES, FitJobs, Retry, Target, active_grant, claim, sent_nothing, subject};
use crate::ai::{
    AiCallContext, AttemptCheck, AttemptRefusal, BoxFuture, CandidateCallError,
    CandidateCompletion, CandidateRequest, EmbeddingSupport, JsonSchema, LlmError, RefusalReason,
};
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::fit::claims;
use crate::fit::explain::{self, Answer, PURPOSE_EXPLAIN};
use crate::fit::verify::Source;
use crate::fit::{
    CriterionDetail, ExplanationOutcome, NewExplanation, PROMPT_VERSION, current_explanation,
    current_explanation_input, read, store_explanation,
};
use crate::ids::{BusinessUnitId, CandidateId, JobId};
use crate::jobs::Criterion;
use crate::privacy::ai_audit::{self, NewAiAuditEntry};
use crate::privacy::ai_inputs;
use crate::privacy::audit::{
    Actor, AuditEvent, DispatchedCall, EvaluatedInputs, NewAuditEntry, Subject as AuditSubject,
};
use crate::privacy::guard::{ConsentProof, ConsentTicket};
use crate::queue::{ExplainFitInput, ResumeQueue};
use crate::repo::{self, tenant_sql};
use crate::resumes::PageSpan;
use crate::tenancy::TenantTx;

const JOB_TEXT: &str = "\
SELECT title, description FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const SOURCE: &str = "\
SELECT source_text, page_map::text AS page_map FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// The application's evaluation, only when it is of these inputs, with its configuration and the
/// dimensions of that configuration's vectors. The commit locks it, so an evaluation write and an
/// explanation write of one application never run at once.
const EVALUATION: &str = "\
SELECT e.criteria_details::text AS details, e.config_digest,
  (SELECT v.dimensions FROM job_criterion_embeddings v
   WHERE v.organization_id = e.organization_id AND v.business_unit_id = e.business_unit_id
     AND v.job_id = e.job_id AND v.config_digest = e.config_digest
   LIMIT 1) AS dimensions
FROM application_fit_evaluations e
WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.application_id = $3
  AND e.resume_parse_id = $4 AND e.criteria_digest = $5 AND e.consent_grant_id = $6
FOR UPDATE OF e";

/// Asks for the explanation of one application. The job does nothing when the stored one is
/// current or there is no current evaluation.
pub async fn request_explanation(
    queue: &dyn ResumeQueue,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<(), DbError> {
    let input = ExplainFitInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        application_id: application,
    };
    queue.explain_fit(tx.conn(), &input).await
}

/// What the call is made from.
#[derive(Clone, Copy)]
struct Inputs {
    target: Target,
    candidate: CandidateId,
    job_id: Uuid,
    criteria_digest: [u8; 32],
    parse: Uuid,
    hash: [u8; 32],
}

impl Inputs {
    fn dispatched_call(&self, attempt_key: &str, sent: &[Uuid]) -> DispatchedCall {
        DispatchedCall {
            parse_id: self.parse,
            attempt_key: attempt_key.to_owned(),
            usage_record_ids: sent.to_vec(),
            evaluation: Some(EvaluatedInputs {
                application_id: self.target.application,
                inputs: hex::encode(self.hash),
            }),
        }
    }
}

/// How the call ended. `sent` lists the usage records of the requests that reached the provider.
enum End {
    Answer(Box<CandidateCompletion<Answer>>),
    Failed { code: &'static str, sent: Vec<Uuid> },
    Superseded { sent: Vec<Uuid> },
    ConsentChanged { sent: Vec<Uuid> },
}

impl End {
    fn sent(&self) -> &[Uuid] {
        match self {
            Self::Answer(completion) => &completion.sent,
            Self::Failed { sent, .. }
            | Self::Superseded { sent }
            | Self::ConsentChanged { sent } => sent,
        }
    }

    fn dispatched(&self) -> bool {
        match self {
            // Accounting that fails after the first request lists nothing.
            Self::Answer(_) | Self::Failed { .. } => true,
            Self::Superseded { sent } | Self::ConsentChanged { sent } => !sent.is_empty(),
        }
    }
}

/// Every outbound attempt is for the inputs the application still has.
struct StillCurrent<'a> {
    jobs: &'a FitJobs,
    inputs: Inputs,
    now: Timestamp,
}

impl AttemptCheck for StillCurrent<'_> {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        _proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            let support = self
                .jobs
                .gateway
                .embedding_support(tx, false)
                .await
                .map_err(|_| AttemptRefusal::Refused("superseded"))?;
            let open = self
                .jobs
                .unchanged(tx, &self.inputs, &support, self.now)
                .await
                .map_err(AttemptRefusal::Unavailable)?;
            if open == Some(true) {
                Ok(())
            } else {
                Err(AttemptRefusal::Refused("superseded"))
            }
        })
    }
}

/// The turns of the applications a process is explaining: one run at a time for each. The claim
/// of a call does not do this alone, because a request by staff deletes it while the call may
/// be in flight. The run that waited then finds the explanation stored.
#[derive(Default)]
pub struct ExplanationTurns(Mutex<HashMap<Uuid, Weak<Turn>>>);

type Turn = tokio::sync::Mutex<()>;

impl ExplanationTurns {
    async fn wait(&self, application: Uuid) -> OwnedMutexGuard<()> {
        let turn = {
            let mut turns = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            turns.retain(|_, turn| turn.strong_count() > 0);
            turns
                .get(&application)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| {
                    let turn = Arc::new(Turn::default());
                    turns.insert(application, Arc::downgrade(&turn));
                    turn
                })
        };
        turn.lock_owned().await
    }
}

impl FitJobs {
    /// [`Self::explain`], after any other run of the application that has the same `turns`.
    pub async fn explain_in_turn(
        &self,
        turns: &ExplanationTurns,
        input: ExplainFitInput,
    ) -> Result<(), Retry> {
        let _turn = turns.wait(input.application_id).await;
        self.explain(input).await
    }

    /// Explains the current score of one application. With no current evaluation, no active
    /// grant, an explanation of the current inputs, or a job that is not open, it calls no
    /// provider. A refusal before anything is sent either ends the run, for the hourly sweep
    /// to ask again, or is retried, or is stored as `failed` when another try would end the
    /// same way.
    pub async fn explain(&self, input: ExplainFitInput) -> Result<(), Retry> {
        let target = Target {
            organization: crate::ids::OrganizationId::from_uuid(input.organization_id),
            unit: BusinessUnitId::from_uuid(input.business_unit_id),
            application: input.application_id,
            in_bulk: false,
        };
        let Some((inputs, ticket, request, claim)) = self.prepare(target).await? else {
            return Ok(());
        };
        let ctx = AiCallContext {
            organization_id: target.organization.as_uuid(),
            purpose: PURPOSE_EXPLAIN,
            request_id: Uuid::new_v4().to_string(),
        };
        let check = StillCurrent {
            jobs: self,
            inputs,
            now: self.clock.now(),
        };
        let result = self
            .gateway
            .complete_for_candidate::<Answer>(&ctx, &ticket, request, &check)
            .await;
        if result.as_ref().is_err_and(sent_nothing) {
            self.give_back(target, inputs.candidate, claim).await;
        }
        let end = match result {
            Ok(completion) => End::Answer(Box::new(completion)),
            Err(CandidateCallError::AttemptRefused { reason, sent }) => match reason {
                RefusalReason::Consent => End::ConsentChanged { sent },
                RefusalReason::Superseded | RefusalReason::Feature(_) => End::Superseded { sent },
            },
            Err(
                CandidateCallError::AuthorizationUnavailable { sent }
                | CandidateCallError::AccountingUnavailable { sent },
            ) => End::Failed {
                code: claims::ASK_AGAIN_CODE,
                sent,
            },
            Err(CandidateCallError::AfterDispatch { cause, sent }) => End::Failed {
                code: match cause {
                    LlmError::SchemaViolation => "invalid_answer",
                    _ if claims::may_ask_again(&cause) => claims::ASK_AGAIN_CODE,
                    _ => "provider_error",
                },
                sent,
            },
            // Nothing was sent. Reads show no explanation with no provider, and the budget
            // does not come back within the retries.
            Err(CandidateCallError::Llm(
                LlmError::NotConfigured | LlmError::BudgetExhausted { .. },
            )) => return Ok(()),
            // Nothing was sent, and another try would end the same way.
            Err(CandidateCallError::Llm(LlmError::Unsupported { .. })) => {
                return self.refuse(&inputs, &ticket, "unsupported").await;
            }
            Err(CandidateCallError::Llm(LlmError::InputTooLarge { .. })) => {
                return self.refuse(&inputs, &ticket, "input_too_large").await;
            }
            Err(_) => return Err(Retry),
        };
        self.finish_explanation(&inputs, &ticket, &end).await
    }

    /// The guard, the inputs and the ticket, under one transaction.
    async fn prepare(
        &self,
        target: Target,
    ) -> Result<Option<(Inputs, ConsentTicket, CandidateRequest, Uuid)>, Retry> {
        let mut tx = self.begin(target.organization).await?;
        let now = self.clock.now();
        let Some(found) = subject(&mut tx, &self.keys, &target, now).await? else {
            return Ok(None);
        };
        let candidate = CandidateId::from_uuid(found.candidate);
        let Some(proof) = active_grant(&mut tx, target.unit, candidate, now).await? else {
            ai_audit::record_skip(
                &mut tx,
                target.unit,
                candidate,
                Purpose::AiScoring,
                PURPOSE_EXPLAIN,
                Actor::System,
                None,
                now,
            )
            .await?;
            tx.commit().await?;
            return Ok(None);
        };
        // Read again under the candidate lock.
        let Some((parse, grant)) = subject(&mut tx, &self.keys, &target, now)
            .await?
            .and_then(|subject| subject.eligible())
        else {
            return Ok(None);
        };
        if grant != proof.consent_id().as_uuid() {
            return Ok(None);
        }
        // The criteria, the hash and the job's text are read under this lock.
        lock_application_and_job(&mut tx, target, found.job).await?;
        // Before the evaluation row is locked below (ADR 0008 §3).
        claims::lock(&mut tx, target.application, PURPOSE_EXPLAIN).await?;
        let Some(job) = read::jobs(&mut tx, target.unit, &[found.job])
            .await?
            .remove(&found.job)
        else {
            return Ok(None);
        };
        // No paid call while the job is not open: the next opening asks again.
        if !job.open || job.criteria.is_empty() {
            return Ok(None);
        }
        let support = self
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .map_err(|_| Retry)?;
        let Some(current) = current_explanation_input(
            &mut tx,
            &self.keys,
            &support,
            target.unit,
            target.application,
        )
        .await?
        else {
            return Ok(None);
        };
        if current.resume_parse_id != parse {
            return Ok(None);
        }
        let inputs = Inputs {
            target,
            candidate,
            job_id: found.job,
            criteria_digest: job.criteria_digest,
            parse,
            hash: current.input_hash,
        };
        if evaluation(&mut tx, &inputs, grant, &support)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let stored =
            current_explanation(&mut tx, target.unit, target.application, &inputs.hash, now)
                .await?;
        if stored.is_some_and(|stored| stored.status == crate::fit::ExplanationStatus::Succeeded) {
            return Ok(None);
        }
        let (title, description) = job_text(&mut tx, target.unit, found.job).await?;
        let resume = ai_inputs::resume_pages(&mut tx, &proof, parse)
            .await
            .map_err(|_| Retry)?;
        let request = CandidateRequest {
            instructions: explain::INSTRUCTIONS.to_owned(),
            inputs: vec![
                ai_inputs::job_requirements(&proof, &title, &description, &job.criteria),
                resume,
            ],
            schema: JsonSchema::new(explain::schema()).map_err(|_| Retry)?,
            max_output_tokens: explain::MAX_OUTPUT_TOKENS,
            image: None,
        };
        let ticket = proof.ticket();
        let wanted = claims::Claimed {
            unit: target.unit,
            candidate: candidate.as_uuid(),
            application: target.application,
            purpose: PURPOSE_EXPLAIN,
            input_hash: inputs.hash,
        };
        let Some(claim) = claims::take(&mut tx, &wanted, now).await? else {
            return Ok(None);
        };
        tx.commit().await?;
        Ok(Some((inputs, ticket, request, claim)))
    }

    /// Stores that the inputs of this call cannot be explained. Nothing was sent.
    async fn refuse(
        &self,
        inputs: &Inputs,
        ticket: &ConsentTicket,
        failure_code: &str,
    ) -> Result<(), Retry> {
        let target = inputs.target;
        let mut tx = self.begin(target.organization).await?;
        let now = self.clock.now();
        let proof = active_grant(&mut tx, target.unit, inputs.candidate, now).await?;
        lock_application_and_job(&mut tx, target, inputs.job_id).await?;
        let support = self
            .gateway
            .embedding_support(&mut tx, true)
            .await
            .map_err(|_| Retry)?;
        // What changed since asks for its own explanation.
        if !proof.is_some_and(|proof| proof.matches(ticket))
            || self
                .unchanged(&mut tx, inputs, &support, now)
                .await?
                .is_none()
        {
            return Ok(());
        }
        claims::clear(&mut tx, target.application, Some(PURPOSE_EXPLAIN)).await?;
        store_explanation(
            &mut tx,
            target.unit,
            &NewExplanation {
                application_id: target.application,
                input_hash: inputs.hash,
                resume_parse_id: inputs.parse,
                outcome: ExplanationOutcome::Failed { failure_code },
            },
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `None` when the application no longer has the inputs of the call, else whether its job
    /// is open.
    async fn unchanged(
        &self,
        tx: &mut TenantTx,
        inputs: &Inputs,
        support: &EmbeddingSupport,
        now: Timestamp,
    ) -> Result<Option<bool>, DbError> {
        let eligible = subject(tx, &self.keys, &inputs.target, now)
            .await?
            .and_then(|subject| subject.eligible());
        let current = current_explanation_input(
            tx,
            &self.keys,
            support,
            inputs.target.unit,
            inputs.target.application,
        )
        .await?;
        let job = read::jobs(tx, inputs.target.unit, &[inputs.job_id])
            .await?
            .remove(&inputs.job_id);
        let same = eligible.is_some_and(|(parse, _)| parse == inputs.parse)
            && current.is_some_and(|current| current.input_hash == inputs.hash);
        Ok(job
            .filter(|job| same && job.criteria_digest == inputs.criteria_digest)
            .map(|job| job.open))
    }

    /// Ends the run. The call is never made again because this failed.
    async fn finish_explanation(
        &self,
        inputs: &Inputs,
        ticket: &ConsentTicket,
        end: &End,
    ) -> Result<(), Retry> {
        let attempt_key = format!("{PURPOSE_EXPLAIN}:{}", Uuid::new_v4());
        for tries in 1..=FINALIZE_TRIES {
            match self
                .finalize_explanation(inputs, ticket, &attempt_key, end)
                .await
            {
                Ok(()) => return Ok(()),
                Err(_) if tries < FINALIZE_TRIES => {
                    let jitter = u64::from(Uuid::new_v4().as_bytes()[0]);
                    tokio::time::sleep(Duration::from_millis(100 * u64::from(tries) + jitter))
                        .await;
                }
                Err(error) => {
                    if !end.dispatched() {
                        return Err(error.into());
                    }
                    tracing::error!(
                        application_id = %inputs.target.application,
                        "a dispatched explanation could not be finalized"
                    );
                }
            }
        }
        Ok(())
    }

    /// One transaction: the candidate, the application, the job, the evaluation and the audit
    /// chain head, locked in that order, the claim of the call's key and the single outcome.
    async fn finalize_explanation(
        &self,
        inputs: &Inputs,
        ticket: &ConsentTicket,
        attempt_key: &str,
        end: &End,
    ) -> Result<(), DbError> {
        let target = inputs.target;
        let mut tx = self.begin(target.organization).await?;
        let now = self.clock.now();
        let proof = active_grant(&mut tx, target.unit, inputs.candidate, now).await?;
        lock_application_and_job(&mut tx, target, inputs.job_id).await?;
        claims::lock(&mut tx, target.application, PURPOSE_EXPLAIN).await?;
        let support = self
            .gateway
            .embedding_support(&mut tx, true)
            .await
            .map_err(|_| DbError::Query("the embedding configuration cannot be read".into()))?;
        let grant = ticket.consent_id().as_uuid();
        let details = evaluation(&mut tx, inputs, grant, &support).await?;
        if end.dispatched() && !claim(&mut tx, target, attempt_key, now).await? {
            return Ok(());
        }
        let same_grant = proof.as_ref().filter(|proof| proof.matches(ticket));
        let call = || inputs.dispatched_call(attempt_key, end.sent());
        let consent_changed = || AuditEvent::AiDiscardedConsentChanged {
            purpose: Purpose::AiScoring,
            feature: PURPOSE_EXPLAIN,
            consent_id: ticket.consent_id(),
            latest_consent_id: proof.as_ref().map(ConsentProof::consent_id),
            call: Some(call()),
        };
        let superseded = || AuditEvent::AiDiscardedSuperseded {
            purpose: Purpose::AiScoring,
            feature: PURPOSE_EXPLAIN,
            call: call(),
        };
        // The record of a call whose answer is not stored, and whether to ask again.
        let (event, again) = match (end, same_grant) {
            (_, None) => (Some(consent_changed()), proof.is_some()),
            (End::ConsentChanged { .. }, _) => (Some(consent_changed()), true),
            (End::Failed { code, .. }, _) => (
                Some(AuditEvent::AiFailedAfterCall {
                    feature: PURPOSE_EXPLAIN,
                    failure_code: code,
                    provider: None,
                    model: None,
                    call: call(),
                }),
                false,
            ),
            (End::Superseded { .. }, _) => (Some(superseded()), true),
            (End::Answer(completion), Some(proof)) => match details {
                Some(details)
                    if self
                        .unchanged(&mut tx, inputs, &support, now)
                        .await?
                        .is_some() =>
                {
                    self.store_answer(
                        &mut tx,
                        inputs,
                        proof,
                        attempt_key,
                        completion,
                        &details,
                        now,
                    )
                    .await?;
                    claims::clear(&mut tx, target.application, Some(PURPOSE_EXPLAIN)).await?;
                    (None, false)
                }
                _ => (Some(superseded()), true),
            },
        };
        if let Some(event) = event.filter(|_| end.dispatched()) {
            repo::audit_logs::append(
                &mut tx,
                &NewAuditEntry {
                    business_unit_id: Some(target.unit),
                    actor: Actor::System,
                    subject: AuditSubject::Candidate(inputs.candidate),
                    event,
                    trace_id: None,
                    occurred_at: now,
                },
            )
            .await?;
        }
        if again {
            let own = Some(inputs.hash);
            claims::no_wait(&mut tx, target.application, PURPOSE_EXPLAIN, own).await?;
            request_explanation(&*self.queue, &mut tx, target.unit, target.application).await?;
        }
        tx.commit().await
    }

    /// Verifies the answer and stores it with its audit row.
    #[allow(clippy::too_many_arguments)]
    async fn store_answer(
        &self,
        tx: &mut TenantTx,
        inputs: &Inputs,
        proof: &ConsentProof,
        attempt_key: &str,
        completion: &CandidateCompletion<Answer>,
        details: &[CriterionDetail],
        now: Timestamp,
    ) -> Result<(), DbError> {
        let target = inputs.target;
        let job = read::jobs(tx, target.unit, &[inputs.job_id])
            .await?
            .remove(&inputs.job_id)
            .ok_or_else(|| DbError::Query("the job of an application is gone".into()))?;
        let criteria: &[Criterion] = &job.criteria;
        let row = sqlx::query(&tenant_sql(SOURCE))
            .bind(target.organization.as_uuid())
            .bind(target.unit.as_uuid())
            .bind(inputs.parse)
            .fetch_one(tx.conn())
            .await?;
        let text: String = row.try_get("source_text")?;
        let page_map: Vec<PageSpan> = row
            .try_get::<Option<&str>, _>("page_map")?
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| DbError::Query("a stored page map does not parse".into()))?
            .unwrap_or_default();
        let similarity: HashMap<Uuid, u16> = details
            .iter()
            .map(|detail| (detail.criterion_id, detail.similarity))
            .collect();
        let explained = explain::verified(
            &Source {
                text: &text,
                page_map: &page_map,
            },
            criteria,
            &similarity,
            completion.value.clone(),
        );
        let entry = ai_audit::append(
            tx,
            proof,
            NewAiAuditEntry {
                completion,
                feature: PURPOSE_EXPLAIN,
                prompt_version: PROMPT_VERSION,
                weights: &explain::audit_weights(criteria),
                outcome: &explain::audit_outcome(inputs.parse, criteria, &explained),
            },
            now,
        )
        .await
        .map_err(|error| DbError::Query(Box::new(error)))?;
        store_explanation(
            tx,
            target.unit,
            &NewExplanation {
                application_id: target.application,
                input_hash: inputs.hash,
                resume_parse_id: inputs.parse,
                outcome: ExplanationOutcome::Succeeded {
                    items: &explained.items,
                    downgraded_count: explained.downgraded_count,
                    consent_grant_id: proof.consent_id().as_uuid(),
                    ai_audit_entry_id: entry.as_uuid(),
                },
            },
            now,
        )
        .await?;
        sqlx::query(&tenant_sql(
            "UPDATE ai_call_finalizations SET ai_audit_entry_id = $4
             WHERE /*tenant*/organization_id = $1 AND subject_id = $2 AND call_attempt_key = $3",
        ))
        .bind(target.organization.as_uuid())
        .bind(target.application)
        .bind(attempt_key)
        .bind(entry.as_uuid())
        .execute(tx.conn())
        .await?;
        Ok(())
    }
}

async fn evaluation(
    tx: &mut TenantTx,
    inputs: &Inputs,
    grant: Uuid,
    support: &EmbeddingSupport,
) -> Result<Option<Vec<CriterionDetail>>, DbError> {
    let EmbeddingSupport::Configured(configuration) = support else {
        return Ok(None);
    };
    let row = sqlx::query(&tenant_sql(EVALUATION))
        .bind(inputs.target.organization.as_uuid())
        .bind(inputs.target.unit.as_uuid())
        .bind(inputs.target.application)
        .bind(inputs.parse)
        .bind(&inputs.criteria_digest[..])
        .bind(grant)
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let dimensions = row
        .try_get::<Option<i32>, _>("dimensions")?
        .and_then(|dimensions| usize::try_from(dimensions).ok());
    let stored: String = row.try_get("config_digest")?;
    if dimensions.is_none_or(|dimensions| configuration.digest(dimensions) != stored) {
        return Ok(None);
    }
    serde_json::from_str(row.try_get("details")?)
        .map(Some)
        .map_err(|_| DbError::Query("a stored evaluation does not parse".into()))
}

/// The application, then its job, `FOR SHARE` behind the job gate: what §2.2 of the spec takes
/// after the candidate.
async fn lock_application_and_job(
    tx: &mut TenantTx,
    target: Target,
    job: Uuid,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "SELECT 1 FROM applications
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         FOR SHARE",
    ))
    .bind(target.organization.as_uuid())
    .bind(target.unit.as_uuid())
    .bind(target.application)
    .execute(tx.conn())
    .await?;
    repo::jobs::get_for_scoring(tx, target.unit, JobId::from_uuid(job)).await?;
    Ok(())
}

async fn job_text(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: Uuid,
) -> Result<(String, String), DbError> {
    let row = sqlx::query(&tenant_sql(JOB_TEXT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
    Ok((row.try_get("title")?, row.try_get("description")?))
}
