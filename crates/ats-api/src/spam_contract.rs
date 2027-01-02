//! The bodies of the suspected spam cluster operations (analytics and spam spec §8.5 to §8.7).

use ats_core::spam::model::{ClusterReason, ClusterStatus, MemberOutcome, ReviewDecision};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::pipeline_contract::{
    LiveOfferApplication, PipelineStageCategory, PipelineStageDefaultKey, StalePipelineApplication,
};

macro_rules! contract_words {
    ($(#[$doc:meta])* $name:ident from $source:ident { $($variant:ident,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant,)*
        }

        impl From<$source> for $name {
            fn from(value: $source) -> Self {
                match value {
                    $($source::$variant => Self::$variant,)*
                }
            }
        }

        impl From<$name> for $source {
            fn from(value: $name) -> Self {
                match value {
                    $($name::$variant => Self::$variant,)*
                }
            }
        }
    };
}

contract_words! {
    SpamClusterStatus from ClusterStatus { Open, ConfirmedSpam, Dismissed, Merged, }
}

contract_words! {
    SpamClusterReason from ClusterReason {
        NearDuplicateResume, NetworkBurst, ApplicationBurst, MatchesConfirmedSpam,
    }
}

contract_words! {
    SpamMemberOutcome from MemberOutcome { Rejected, Kept, }
}

contract_words! {
    SpamReviewDecision from ReviewDecision { ConfirmSpam, Dismiss, }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamClusterJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamCluster {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub status: SpamClusterStatus,
    pub reasons: Vec<SpamClusterReason>,
    pub revision: i32,
    pub member_count: i32,
    pub candidate_count: i32,
    pub job_count: i32,
    /// The first 5 jobs by title; `job_count` counts them all.
    #[schema(max_items = 5)]
    pub jobs: Vec<SpamClusterJob>,
    #[schema(format = DateTime)]
    pub first_member_at: String,
    #[schema(format = DateTime)]
    pub last_member_at: String,
    #[schema(required = true, format = DateTime)]
    pub reviewed_at: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamClusterList {
    pub items: Vec<SpamCluster>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamMemberCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// `null` when the caller sees the name masked.
    #[schema(required = true)]
    pub display_name: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamMemberStage {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// `null` for a default stage that keeps the name of its `default_key`.
    #[schema(required = true)]
    pub name: Option<String>,
    #[schema(required = true)]
    pub default_key: Option<PipelineStageDefaultKey>,
    pub category: PipelineStageCategory,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamClusterMember {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    pub job: SpamClusterJob,
    pub candidate: SpamMemberCandidate,
    /// Its `id` is the `from_stage_id` of a selection.
    pub current_stage: SpamMemberStage,
    /// The application's revision: the `expected_revision` of a selection.
    pub revision: i64,
    pub source: String,
    #[schema(format = DateTime)]
    pub applied_at: String,
    pub reasons: Vec<SpamClusterReason>,
    /// `64 − d` for a near duplicate, `d` the smallest Hamming distance to another member.
    #[schema(required = true)]
    pub similarity: Option<i16>,
    /// `null` until a review.
    #[schema(required = true)]
    pub outcome: Option<SpamMemberOutcome>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamClusterDetail {
    pub cluster: SpamCluster,
    pub members: Vec<SpamClusterMember>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpamSelection {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub from_stage_id: Uuid,
    pub expected_revision: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewSpamCluster {
    pub decision: SpamReviewDecision,
    /// The cluster revision the reviewer saw.
    pub revision: i32,
    /// Empty for `dismiss`; 1 to 500 members of the cluster for `confirm_spam`.
    #[schema(max_items = 500)]
    pub reject: Vec<SpamSelection>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamClusterReviewResult {
    pub cluster: SpamCluster,
    #[schema(value_type = Vec<String>)]
    pub rejected: Vec<Uuid>,
    /// Every other member, loaded on the page or not.
    #[schema(value_type = Vec<String>)]
    pub kept: Vec<Uuid>,
    #[schema(value_type = Vec<String>)]
    pub bulk_move_ids: Vec<Uuid>,
}

/// `spam-cluster-changed`, `spam-cluster-reviewed`, `stage-conflict`, or `offer-live`.
#[derive(Serialize, ToSchema)]
pub struct SpamClusterReviewConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// The cluster's current revision, for `spam-cluster-changed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub revision: Option<i32>,
    /// For `stage-conflict`, each stale application.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub items: Option<Vec<StalePipelineApplication>>,
    /// Each application held by a live offer, for `offer-live` or alongside stale items for `stage-conflict`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub offers: Option<Vec<LiveOfferApplication>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpamSummary {
    pub open_clusters: i64,
    pub applications_in_open_clusters: i64,
    /// Whether the caller holds `spam.review` in the unit.
    pub can_review: bool,
}
