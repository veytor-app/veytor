//! The items of a fit explanation (resume-parsing-matching-and-explainability spec §§5.7, 7.7,
//! 7.8), as `fit_explanations.items` stores them and the API returns them.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::fast_apply::stored_names;

stored_names! {
    /// `fit_explanations.status`.
    ExplanationStatus { Pending = "pending", Succeeded = "succeeded", Failed = "failed", }
    ExplanationDimension {
        SkillRelevance = "skill_relevance",
        ExperienceRelevance = "experience_relevance",
    }
    /// The polarity of a verified item; `unverified` replaces what the model claimed.
    ExplanationPolarity {
        Supporting = "supporting",
        Contradicting = "contradicting",
        Missing = "missing",
        Unverified = "unverified",
    }
    ExplanationEvidence {
        Verified = "verified",
        Relocated = "relocated",
        Unverified = "unverified",
        None = "none",
    }
}

/// Where a statement was found. Offsets are UTF-16 code units of the parse's `source_text`. The
/// quote is candidate PII.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source_type", rename_all = "snake_case")]
pub enum Citation {
    Resume {
        page: u32,
        start: u32,
        end: u32,
        quote: String,
    },
    Transcript {
        start_ms: u64,
        end_ms: u64,
        quote: String,
    },
}

// The quote and the statement are candidate PII, so `Debug` leaves them out.
impl std::fmt::Debug for Citation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Resume {
                page, start, end, ..
            } => f
                .debug_struct("Resume")
                .field("page", page)
                .field("start", start)
                .field("end", end)
                .finish_non_exhaustive(),
            Self::Transcript {
                start_ms, end_ms, ..
            } => f
                .debug_struct("Transcript")
                .field("start_ms", start_ms)
                .field("end_ms", end_ms)
                .finish_non_exhaustive(),
        }
    }
}

/// One entry of `fit_explanations.items`, after verification.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplanationItem {
    pub criterion_id: Uuid,
    pub dimension: ExplanationDimension,
    pub polarity: ExplanationPolarity,
    pub statement: String,
    pub evidence: ExplanationEvidence,
    pub citation: Option<Citation>,
}

impl std::fmt::Debug for ExplanationItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExplanationItem")
            .field("criterion_id", &self.criterion_id)
            .field("dimension", &self.dimension)
            .field("polarity", &self.polarity)
            .field("evidence", &self.evidence)
            .field("citation", &self.citation)
            .finish_non_exhaustive()
    }
}
