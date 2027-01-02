//! One paid call per draft. A committed claim precedes dispatch. Replays can
//! expire a stranded claim but never dispatch it again (ADR 0026 A4).
use super::super::Segment;
use super::{Answer, Input, Item, JOB, PURPOSE, VERSION, validate};
use crate::ai::BoxFuture;
use crate::ai::{
    AiCallContext, AttemptCheck, AttemptRefusal, CandidateCallError, CandidateRequest, Clock,
    LlmGateway,
};
use crate::config::DatabaseSettings;
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::privacy::{
    ai_audit::{self, Committed, NewAiAuditEntry, Weights},
    audit::{Actor, DispatchedCall},
    guard::{ConsentError, ConsentProof, ConsentTicket, require_active_consent_at},
};
use crate::repo::tenant_sql;
use crate::tenancy::{TenantScope, TenantTx};
use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json};
use std::sync::Arc;
use std::time::Duration;
use underway::job::{Job, To};
use uuid::Uuid;

const CLAIM_LIFETIME: Duration = Duration::from_secs(15 * 60);
// The database clock times the recovery task and the app clock times the claim.
// The margin keeps a small difference from running it before the claim expires.
const RECOVERY_DELAY: Duration = CLAIM_LIFETIME.saturating_add(Duration::from_secs(60));

const CURRENT: &str = concat!(
    super::super::privacy::before_withdrawal!(
        "
SELECT EXISTS (SELECT 1 FROM interviews i
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.id = $3
  AND i.status <> 'purged' AND EXISTS (SELECT 1 FROM interview_syntheses s
      WHERE s.organization_id = i.organization_id AND s.business_unit_id = i.business_unit_id
        AND s.interview_id = i.id AND s.id = $4 AND s.status = 'pending')"
    ),
    ")"
);
const TARGET: &str = "
SELECT i.candidate_id FROM interviews i JOIN interview_syntheses s
ON s.organization_id = i.organization_id AND s.business_unit_id = i.business_unit_id AND s.interview_id = i.id
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.id = $3
AND s.id = $4 AND s.status = 'pending'";
const LOCK_PENDING: &str = "
SELECT id FROM interview_syntheses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3
AND id = $4 AND status = 'pending' FOR UPDATE";
const CLAIM: &str = "
UPDATE interview_syntheses SET claimed_at = $5::text::timestamptz
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3
AND id = $4 AND status = 'pending' AND claimed_at IS NULL
RETURNING template_snapshot";
const EXPIRE: &str = "
UPDATE interview_syntheses SET status = 'failed', completed_at = $5::text::timestamptz
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3
AND id = $4 AND status = 'pending' AND claimed_at <= $5::text::timestamptz - make_interval(secs => $6::double precision)";
const TRANSCRIPT: &str = super::super::privacy::before_withdrawal!(
    "
SELECT i.transcript_segments_json FROM interviews i
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.id = $3
AND i.status <> 'purged' AND i.transcript_segments_json IS NOT NULL"
);
const FINISH: &str = "
UPDATE interview_syntheses SET status = $5, completed_at = $6::text::timestamptz,
    items = $7, dropped_items = $8, ai_audit_entry_id = $9, model = $10, truncated = $11
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3
AND id = $4 AND status = 'pending'";

impl Input {
    async fn begin(&self, pool: &PgPool) -> Result<TenantTx, DbError> {
        let scope = TenantScope::new(OrganizationId::from_uuid(self.organization_id));
        TenantTx::begin_guarded(pool, &scope, DatabaseSettings::DEFAULT_LOCK_TIMEOUT).await
    }
    fn unit(&self) -> BusinessUnitId {
        BusinessUnitId::from_uuid(self.business_unit_id)
    }
    async fn current(&self, tx: &mut TenantTx) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(&tenant_sql(CURRENT))
            .bind(self.organization_id)
            .bind(self.business_unit_id)
            .bind(self.interview_id)
            .bind(self.synthesis_id)
            .fetch_one(tx.conn())
            .await?)
    }
    async fn target(&self, tx: &mut TenantTx) -> Result<Option<CandidateId>, DbError> {
        Ok(sqlx::query_scalar::<_, Uuid>(&tenant_sql(TARGET))
            .bind(self.organization_id)
            .bind(self.business_unit_id)
            .bind(self.interview_id)
            .bind(self.synthesis_id)
            .fetch_optional(tx.conn())
            .await?
            .map(CandidateId::from_uuid))
    }
    // Recheck after locking the candidate. A correction can replace the draft
    // while the call is in flight, and a replay can expire its claim.
    async fn lock_pending(&self, tx: &mut TenantTx) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar::<_, Uuid>(&tenant_sql(LOCK_PENDING))
            .bind(self.organization_id)
            .bind(self.business_unit_id)
            .bind(self.interview_id)
            .bind(self.synthesis_id)
            .fetch_optional(tx.conn())
            .await?
            .is_some())
    }
    async fn finish(
        &self,
        tx: &mut TenantTx,
        now: Timestamp,
        status: &str,
        result: Option<Stored>,
    ) -> Result<(), DbError> {
        let (items, dropped, audit, model, truncated) = match result {
            Some(s) => (
                Some(Json(s.items)),
                s.dropped as i32,
                Some(s.audit),
                Some(s.model),
                s.truncated,
            ),
            None => (None, 0, None, None, false),
        };
        let changed = sqlx::query(&tenant_sql(FINISH))
            .bind(self.organization_id)
            .bind(self.business_unit_id)
            .bind(self.interview_id)
            .bind(self.synthesis_id)
            .bind(status)
            .bind(now.to_string())
            .bind(items)
            .bind(dropped)
            .bind(audit)
            .bind(model)
            .bind(truncated)
            .execute(tx.conn())
            .await?;
        if changed.rows_affected() != 1 {
            return Err(DbError::Query("synthesis superseded".into()));
        }
        Ok(())
    }
}

impl AttemptCheck for Input {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        _: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            if self
                .current(tx)
                .await
                .map_err(AttemptRefusal::Unavailable)?
            {
                Ok(())
            } else {
                Err(AttemptRefusal::Refused("synthesis superseded"))
            }
        })
    }
}
struct Stored {
    items: Vec<Item>,
    dropped: u32,
    audit: Uuid,
    model: String,
    truncated: bool,
}
struct Prepared {
    ticket: ConsentTicket,
    request: CandidateRequest,
    attributes: Vec<Uuid>,
    segments: Vec<Segment>,
    truncated: bool,
}

async fn prepare(
    input: &Input,
    tx: &mut TenantTx,
    gateway: &LlmGateway,
    clock: &dyn Clock,
) -> Result<Option<Prepared>, DbError> {
    let Some(candidate) = input.target(tx).await? else {
        return Ok(None);
    };
    let guard = require_active_consent_at(
        tx,
        input.unit(),
        candidate,
        Purpose::InterviewRecording,
        &|| clock.now(),
    )
    .await;
    if !input.lock_pending(tx).await? {
        return Ok(None);
    }
    let proof = match guard {
        Ok(proof) if input.current(tx).await? => proof,
        Ok(_) | Err(ConsentError::NoActiveConsent { .. } | ConsentError::CandidateAnonymized) => {
            let now = clock.now();
            ai_audit::record_skip(
                tx,
                input.unit(),
                candidate,
                Purpose::InterviewRecording,
                PURPOSE,
                Actor::System,
                None,
                now,
            )
            .await?;
            input.finish(tx, now, "skipped_no_consent", None).await?;
            return Ok(None);
        }
        Err(ConsentError::NotFound) => return Ok(None),
        Err(error) => return Err(DbError::Query(Box::new(error))),
    };
    let now = clock.now();
    let template =
        sqlx::query_scalar::<_, Json<Vec<crate::jobs::ScorecardAttribute>>>(&tenant_sql(CLAIM))
            .bind(input.organization_id)
            .bind(input.business_unit_id)
            .bind(input.interview_id)
            .bind(input.synthesis_id)
            .bind(now.to_string())
            .fetch_optional(tx.conn())
            .await?;
    let Some(Json(template)) = template else {
        sqlx::query(&tenant_sql(EXPIRE))
            .bind(input.organization_id)
            .bind(input.business_unit_id)
            .bind(input.interview_id)
            .bind(input.synthesis_id)
            .bind(now.to_string())
            .bind(CLAIM_LIFETIME.as_secs_f64())
            .execute(tx.conn())
            .await?;
        return Ok(None);
    };
    let Json(segments): Json<Vec<Segment>> = sqlx::query_scalar(&tenant_sql(TRANSCRIPT))
        .bind(input.organization_id)
        .bind(input.business_unit_id)
        .bind(input.interview_id)
        .fetch_one(tx.conn())
        .await?;
    let Some((request, sent)) =
        super::prompt::build(tx, &proof, &template, &segments, gateway.settings())?
    else {
        input.finish(tx, now, "failed", None).await?;
        return Ok(None);
    };
    // Commit the recovery task with the claim. A short retry can acknowledge
    // the live claim without losing its deadline, even if publication fails.
    crate::talent::queue::enqueue(tx.conn(), JOB, input, RECOVERY_DELAY).await?;
    Ok(Some(Prepared {
        ticket: proof.ticket(),
        request,
        attributes: template.iter().map(|a| a.id).collect(),
        truncated: sent.len() != segments.len(),
        segments: sent,
    }))
}

fn audit_items(items: &[Item]) -> Value {
    Value::Array(items.iter().map(|item| {
        let evidence:Vec<_>=item.evidence.iter().map(|e| {
            let citations:Vec<_>=e.citations.iter().map(|c|json!({"segment_id":c.segment_id,"start_ms":c.start_ms,"end_ms":c.end_ms})).collect();
            json!({"polarity":e.polarity,"citations":citations})
        }).collect();
        json!({"attribute_id":item.attribute_id,"evidence":evidence,"suggested_rating":item.suggested_rating})
    }).collect())
}

pub async fn run(
    pool: &PgPool,
    gateway: &LlmGateway,
    clock: &dyn Clock,
    input: Input,
) -> Result<(), DbError> {
    let mut tx = input.begin(pool).await?;
    let prepared = prepare(&input, &mut tx, gateway, clock).await?;
    tx.commit().await?;
    let Some(Prepared {
        ticket,
        request,
        attributes,
        segments,
        truncated,
    }) = prepared
    else {
        return Ok(());
    };
    let ctx = AiCallContext {
        organization_id: input.organization_id,
        purpose: PURPOSE,
        request_id: input.synthesis_id.to_string(),
    };
    let result = gateway
        .complete_for_candidate::<Answer>(&ctx, &ticket, request, &input)
        .await;
    let mut tx = input.begin(pool).await?;
    let guard = require_active_consent_at(
        &mut tx,
        input.unit(),
        ticket.candidate_id(),
        Purpose::InterviewRecording,
        &|| clock.now(),
    )
    .await;
    if !input.lock_pending(&mut tx).await? {
        return tx.commit().await;
    }
    let now = clock.now();
    let valid = match guard {
        Ok(proof) => proof.matches(&ticket) && input.current(&mut tx).await?,
        Err(ConsentError::NoActiveConsent { .. } | ConsentError::CandidateAnonymized) => false,
        Err(ConsentError::NotFound) => return tx.commit().await,
        Err(error) => return Err(DbError::Query(Box::new(error))),
    };
    let sent = match &result {
        Ok(completion) => completion.sent.clone(),
        Err(
            CandidateCallError::AfterDispatch { sent, .. }
            | CandidateCallError::AccountingUnavailable { sent }
            | CandidateCallError::AuthorizationUnavailable { sent }
            | CandidateCallError::AttemptRefused { sent, .. },
        ) => sent.clone(),
        Err(_) => Vec::new(),
    };
    let call = (!sent.is_empty()).then(|| DispatchedCall {
        parse_id: input.synthesis_id,
        attempt_key: input.synthesis_id.to_string(),
        usage_record_ids: sent,
        evaluation: None,
    });
    if !valid {
        let latest = crate::repo::privacy_consents::latest(
            &mut tx,
            input.unit(),
            ticket.candidate_id(),
            Purpose::InterviewRecording,
        )
        .await?;
        crate::repo::audit_logs::append(
            &mut tx,
            &crate::privacy::audit::NewAuditEntry {
                business_unit_id: Some(input.unit()),
                actor: Actor::System,
                subject: crate::privacy::audit::Subject::Candidate(ticket.candidate_id()),
                event: crate::privacy::audit::AuditEvent::AiDiscardedConsentChanged {
                    purpose: Purpose::InterviewRecording,
                    feature: PURPOSE,
                    consent_id: ticket.consent_id(),
                    latest_consent_id: latest.map(|row| row.id),
                    call,
                },
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
        input
            .finish(&mut tx, now, "discarded_consent_changed", None)
            .await?;
    } else if let Ok(completion) = result {
        let (items, dropped) = validate(&attributes, &segments, &completion.value);
        let audit=ai_audit::commit(&mut tx,NewAiAuditEntry {
            completion:&completion,feature:PURPOSE,prompt_version:VERSION,weights:&Weights::default(),
            outcome:&json!({"items":audit_items(&items),"dropped_items":dropped,"truncated":truncated})
        },Actor::System,None,now).await.map_err(|e| DbError::Query(Box::new(e)))?;
        match audit {
            Committed::Stored(id) => {
                input
                    .finish(
                        &mut tx,
                        now,
                        "completed",
                        Some(Stored {
                            items,
                            dropped,
                            audit: id.as_uuid(),
                            model: completion.model,
                            truncated,
                        }),
                    )
                    .await?
            }
            Committed::Discarded => {
                input
                    .finish(&mut tx, now, "discarded_consent_changed", None)
                    .await?
            }
        }
    } else {
        // A billed call with no stored result still shows in the candidate's audit log.
        if let Some(call) = call {
            crate::repo::audit_logs::append(
                &mut tx,
                &crate::privacy::audit::NewAuditEntry {
                    business_unit_id: Some(input.unit()),
                    actor: Actor::System,
                    subject: crate::privacy::audit::Subject::Candidate(ticket.candidate_id()),
                    event: crate::privacy::audit::AuditEvent::AiFailedAfterCall {
                        feature: PURPOSE,
                        failure_code: "synthesis_failed",
                        provider: None,
                        model: None,
                        call,
                    },
                    trace_id: None,
                    occurred_at: now,
                },
            )
            .await?;
        }
        input.finish(&mut tx, now, "failed", None).await?;
    }
    tx.commit().await
}

pub async fn job(
    pool: PgPool,
    gateway: LlmGateway,
    clock: Arc<dyn Clock>,
) -> Result<Job<Input, ()>, underway::job::Error> {
    let step_pool = pool.clone();
    Job::builder()
        .step(move |_cx, input: Input| {
            let (pool, gateway, clock) = (step_pool.clone(), gateway.clone(), clock.clone());
            async move {
                run(&pool, &gateway, clock.as_ref(), input)
                    .await
                    .map_err(|e| underway::task::Error::Retryable(e.to_string()))?;
                To::done()
            }
        })
        .name(JOB)
        .pool(pool)
        .build()
        .await
}
