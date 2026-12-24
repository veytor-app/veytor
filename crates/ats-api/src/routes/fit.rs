//! The `fit` member of cards and applications (resume matching spec §7.6).

use std::collections::HashMap;

use ats_core::ai::EmbeddingSupport;
use ats_core::fit::FitTier;
use ats_core::fit::job::{has_resumes, request_reevaluation};
use ats_core::fit::read::{self, Reason, Standing};
use ats_core::ids::{BusinessUnitId, JobId};
use ats_core::tenancy::TenantTx;
use ats_workers::resume_jobs::ResumeQueues;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::ApiError;
use crate::resume_matching_contract::{FitReason, FitStatus, FitSummary, FitTierName};

/// The `fit` of each application of one response, read in `tx` in a fixed number of queries.
pub(crate) struct Fits(HashMap<Uuid, Standing>);

impl Fits {
    pub(crate) async fn read(
        tx: &mut TenantTx,
        state: &AppState,
        unit: BusinessUnitId,
        applications: &[Uuid],
    ) -> Result<Self, ApiError> {
        let support = match &state.llm_gateway {
            Some(gateway) if !applications.is_empty() => gateway
                .embedding_support(tx, false)
                .await
                .map_err(|error| ApiError::Internal(Box::new(error)))?,
            _ => EmbeddingSupport::NotConfigured,
        };
        let standings = read::standings(
            tx,
            &state.digest_keys,
            &support,
            unit,
            applications,
            state.clock.now(),
        )
        .await?;
        Ok(Self(standings))
    }

    /// An application with no standing is of an anonymized candidate, who consents to nothing.
    pub(crate) fn of(&self, application: Uuid) -> FitSummary {
        summary(
            self.0
                .get(&application)
                .copied()
                .unwrap_or(Standing::NotScored(Reason::NoConsent)),
        )
    }
}

/// The queue a change of `job` needs, taken before the transaction that writes: its first use
/// registers it through the pool. `None` when the job has nothing to score again.
pub(crate) async fn reevaluation_queue<'a>(
    state: &'a AppState,
    scope: &BusinessUnitScope,
    job: JobId,
) -> Result<Option<&'a ResumeQueues>, ApiError> {
    let mut read = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let held = has_resumes(&mut read, scope.business_unit.id, job).await?;
    drop(read);
    if held {
        Ok(Some(state.resume_queue().await?))
    } else {
        Ok(None)
    }
}

/// Asks, in the transaction that opened the job or changed its criteria, for its applications to
/// be scored again.
pub(crate) async fn reevaluate(
    queue: Option<&ResumeQueues>,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<(), ApiError> {
    if !has_resumes(tx, unit, job).await? {
        return Ok(());
    }
    // A resume stored since the queue was looked for: nothing is written, and a retry finds it.
    let queue = queue.ok_or_else(|| {
        ApiError::service_unavailable("a resume was stored while the job changed")
    })?;
    Ok(request_reevaluation(queue, tx, unit, job).await?)
}

pub(crate) fn reason(reason: Reason) -> FitReason {
    match reason {
        Reason::NoConsent => FitReason::NoConsent,
        Reason::NoResume => FitReason::NoResume,
        Reason::ParsePending => FitReason::ParsePending,
        Reason::ParseFailed => FitReason::ParseFailed,
        Reason::NoCriteria => FitReason::NoCriteria,
        Reason::Stale => FitReason::Stale,
        Reason::AiNotConfigured => FitReason::AiNotConfigured,
        Reason::CapabilityUnsupported => FitReason::CapabilityUnsupported,
        Reason::EvaluationFailed => FitReason::EvaluationFailed,
    }
}

pub(crate) fn summary(standing: Standing) -> FitSummary {
    let unscored = |status, why| FitSummary {
        status,
        score: None,
        score_100: None,
        tier: None,
        reason: Some(reason(why)),
    };
    match standing {
        Standing::Scored { score_halves, tier } => FitSummary {
            status: FitStatus::Scored,
            score: Some(format!("{}.{}", score_halves / 2, (score_halves % 2) * 5)),
            score_100: Some(score_halves * 10),
            tier: Some(match tier {
                FitTier::High => FitTierName::High,
                FitTier::Medium => FitTierName::Medium,
                FitTier::Low => FitTierName::Low,
            }),
            reason: None,
        },
        Standing::Pending(why) => unscored(FitStatus::Pending, why),
        Standing::NotScored(why) => unscored(FitStatus::NotScored, why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_score_is_a_decimal_string() {
        for (score_halves, text) in [(0, "0.0"), (7, "3.5"), (10, "5.0")] {
            let fit = summary(Standing::Scored {
                score_halves,
                tier: FitTier::Low,
            });
            assert_eq!(fit.score.as_deref(), Some(text));
        }
    }
}
