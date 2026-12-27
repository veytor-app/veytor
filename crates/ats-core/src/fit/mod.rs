//! Match settings, the score and the evaluation of an application (resume-parsing-matching-and-
//! explainability spec §§5.5, 6.6, 6.7, 7.6). No stored type here holds candidate PII: skill names
//! are read from the parse, never copied.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::fast_apply::stored_names;

pub(crate) mod claims;
mod current;
pub mod explain;
mod explanation;
mod input_hash;
pub mod job;
pub mod ranking;
pub mod read;
pub mod score;
pub mod settings;
mod store;
mod verify;

pub(crate) use current::current_explanation_inputs;
pub use current::{CurrentInput, PROMPT_VERSION, current_explanation_input};
pub use explanation::{
    Citation, ExplanationDimension, ExplanationEvidence, ExplanationItem, ExplanationPolarity,
    ExplanationStatus,
};
pub use input_hash::{ExplanationInput, explanation_input_hash};
pub(crate) use store::current_explanations;
pub use store::{
    ExplanationOutcome, NewExplanation, StoreResult, StoredExplanation, current_explanation,
    store_explanation,
};
pub use verify::{
    Claim, ClaimedPolarity, MIN_QUOTE_CHARS, MISSING_CLAIM_MAX_SIMILARITY, Source,
    UnverifiedReason, Verification, verify_claim, verify_quote_exists_in_source,
};

stored_names! {
    /// `application_fit_evaluations.tier` (§6.7).
    FitTier { High = "high", Medium = "medium", Low = "low", }
    /// The seniority a job asks for (§6.6).
    SeniorityLevel {
        Entry = "entry",
        Junior = "junior",
        Mid = "mid",
        Senior = "senior",
        Lead = "lead",
    }
}

/// The weights of the three subscores, which sum to 100 (§6.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchWeights {
    pub overall_skill: u8,
    pub recent_skill: u8,
    pub seniority: u8,
}

/// `jobs.match_settings`, copied into each evaluation (§6.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchSettings {
    pub weights: MatchWeights,
    pub recency_window_months: u8,
    #[serde(default)]
    pub seniority_level: Option<SeniorityLevel>,
}

impl Default for MatchSettings {
    fn default() -> Self {
        Self {
            weights: MatchWeights {
                overall_skill: 40,
                recent_skill: 40,
                seniority: 20,
            },
            recency_window_months: 36,
            seniority_level: None,
        }
    }
}

/// One entry of `application_fit_evaluations.criteria_details` (§5.5). Similarity and the
/// recency factor are per mille.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionDetail {
    pub criterion_id: Uuid,
    /// The positions of the best skills in the parsed profile; absent when it has no skill.
    #[serde(default)]
    pub best_skill_index: Option<u16>,
    #[serde(default)]
    pub best_recent_skill_index: Option<u16>,
    pub similarity: u16,
    pub recency_factor: u16,
    #[serde(default)]
    pub months_since_used: Option<u16>,
}
