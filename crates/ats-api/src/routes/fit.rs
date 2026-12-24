//! The `fit` member of cards and applications (resume matching spec §7.6).

use std::collections::HashMap;

use ats_core::ai::EmbeddingSupport;
use ats_core::fit::FitTier;
use ats_core::fit::read::{self, Reason, Standing};
use ats_core::ids::BusinessUnitId;
use ats_core::tenancy::TenantTx;
use uuid::Uuid;

use crate::app::AppState;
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

fn reason(reason: Reason) -> FitReason {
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

fn summary(standing: Standing) -> FitSummary {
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
