//! The talent pool index (talent-pool-search-and-rediscovery spec §§5 and 6; ADR 0012 sections 1
//! and 2): its storage types, what is indexed and embedded, and the dedicated vector indexes. The
//! search belongs to its slice.
//!
//! The row types leave out the `tsvector` and `vector` columns, which only SQL reads. Rows that
//! hold candidate PII have no `Debug`.

pub mod audit_budget;
mod embedding_config;
pub mod hnsw;
mod identity_runs;
pub mod jobs;
pub mod lookup;
pub mod natural;
pub mod page;
pub(crate) mod privacy;
pub mod protected;
pub mod query;
pub mod query_embedding;
pub mod queue;
pub mod rediscovery;
pub mod sanitize;
pub mod search;
pub mod settings;
mod skills;
mod text;

pub use embedding_config::{EmbeddingConfiguration, embedding_config_digest};
pub use identity_runs::{IdentityRun, identity_runs};
pub use queue::{enqueue_purge, enqueue_refresh};
pub use skills::{MAX_PROFILE_SKILL_KEYS, chip_keys, skill_keys_of};
pub use text::{canonical_text, number_runs};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::fast_apply::stored_names;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId, TalentHnswIndexId, TalentProfileId};

stored_names! {
    /// `talent_profiles.text_config`: the full-text configuration of the search document (§6.2).
    TextConfig { English = "english", Portuguese = "portuguese", Simple = "simple", }
    /// `talent_profiles.location_source`: where the coordinates come from (§5.1).
    LocationSource { Candidate = "candidate", Resume = "resume", }
    /// `talent_hnsw_indexes.state` (ADR 0012 section 2).
    HnswIndexState { Building = "building", Ready = "ready", Dropping = "dropping", }
}

impl TextConfig {
    /// The configuration that stems a candidate's language (§6.2).
    pub fn for_locale(locale: &str) -> Self {
        if locale.starts_with("pt") {
            Self::Portuguese
        } else if locale.starts_with("en") {
            Self::English
        } else {
            Self::Simple
        }
    }
}

/// A `talent_profiles` row without its `search_document`. Candidate PII.
#[derive(Clone, PartialEq)]
pub struct TalentProfile {
    pub id: TalentProfileId,
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    pub resume_parse_id: Uuid,
    pub ai_scoring_grant_id: Uuid,
    pub talent_pool_grant_id: Uuid,
    pub text_config: TextConfig,
    pub skill_keys: Vec<String>,
    pub experience_months: i32,
    pub country_code: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub location_source: Option<LocationSource>,
    pub index_version: i16,
    pub built_from_digest: [u8; 32],
    pub refreshed_at: Timestamp,
}

/// A `talent_profile_embeddings` row without its vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TalentProfileEmbedding {
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    pub talent_profile_id: TalentProfileId,
    pub text_digest: [u8; 32],
    pub model: String,
    pub dimensions: i32,
    pub config_digest: String,
    pub ai_scoring_grant_id: Uuid,
    pub talent_pool_grant_id: Uuid,
}

/// A `talent_query_embeddings` row without its vector (§5.4). It holds no query text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TalentQueryEmbedding {
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    pub config_digest: String,
    pub text_digest: [u8; 32],
    pub model: String,
    pub dimensions: i32,
    pub created_at: Timestamp,
    pub last_used_at: Timestamp,
}

/// A `talent_hnsw_indexes` row: one dedicated index of one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TalentHnswIndex {
    pub id: TalentHnswIndexId,
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    pub config_digest: String,
    pub dimensions: i32,
    pub state: HnswIndexState,
    pub created_at: Timestamp,
    pub state_changed_at: Timestamp,
}
