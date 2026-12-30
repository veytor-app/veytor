//! Suspected spam clusters (analytics and spam spec §8.5 to §8.7). `spam.review` is a permission
//! of users only, so a person always decides.

use std::collections::BTreeMap;

use ats_core::auth::permissions::UnitPermission;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{ApplicationId, BusinessUnitId, JobId, PipelineStageId, SpamClusterId};
use ats_core::privacy::audit::TraceId;
use ats_core::repo;
use ats_core::repo::spam_clusters::{self as clusters, ClusterRow, MemberRow};
use ats_core::spam::cursor::PageCursor;
use ats_core::spam::model::{ClusterReason, ClusterStatus, MemberOutcome};
use ats_core::spam::review::{self, Review, ReviewError, Selection};
use ats_core::tenancy::TenantTx;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::Deserialize;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::jobs::{DEFAULT_LIMIT, MAX_LIMIT};
use crate::spam_contract::{
    ReviewSpamCluster, SpamCluster, SpamClusterDetail, SpamClusterJob, SpamClusterList,
    SpamClusterMember, SpamClusterReviewConflict, SpamClusterReviewResult, SpamClusterStatus,
    SpamMemberCandidate, SpamMemberStage, SpamSummary,
};

/// The unit, for a caller who holds `spam.review` in it.
fn reviewer(scope: &BusinessUnitScope) -> Result<BusinessUnitId, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::SpamReview)?;
    Ok(unit)
}

fn cluster_id(raw: &str) -> Result<SpamClusterId, ApiError> {
    Uuid::parse_str(raw)
        .map(SpamClusterId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

fn page_limit(limit: Option<u32>) -> Result<u32, ApiError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedRequest);
    }
    Ok(limit)
}

fn decode_cursor(text: &str) -> Result<PageCursor, ApiError> {
    PageCursor::decode(text).ok_or(ApiError::MalformedRequest)
}

fn time(micros: i64) -> Result<String, ApiError> {
    Timestamp::from_microsecond(micros)
        .map(|at| at.to_string())
        .map_err(ApiError::internal)
}

fn stored<T>(word: Option<T>) -> Result<T, ApiError> {
    word.ok_or_else(|| ApiError::internal("an unknown stored spam word"))
}

fn reasons(words: &[String]) -> Result<Vec<crate::spam_contract::SpamClusterReason>, ApiError> {
    words
        .iter()
        .map(|word| stored(ClusterReason::parse(word)).map(Into::into))
        .collect()
}

async fn cluster_bodies(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    rows: Vec<ClusterRow>,
) -> Result<Vec<SpamCluster>, ApiError> {
    let ids: Vec<_> = rows
        .iter()
        .map(|row| SpamClusterId::from_uuid(row.id))
        .collect();
    let mut jobs: BTreeMap<Uuid, Vec<SpamClusterJob>> = BTreeMap::new();
    for job in clusters::jobs(tx, unit, &ids).await? {
        jobs.entry(job.cluster_id)
            .or_default()
            .push(SpamClusterJob {
                id: job.job_id,
                title: job.title,
            });
    }
    rows.into_iter()
        .map(|row| {
            Ok(SpamCluster {
                id: row.id,
                status: stored(ClusterStatus::parse(&row.status))?.into(),
                reasons: reasons(&row.reasons)?,
                revision: row.revision,
                member_count: row.member_count,
                candidate_count: row.candidate_count,
                job_count: row.job_count,
                jobs: jobs.remove(&row.id).unwrap_or_default(),
                first_member_at: time(row.first_member_at)?,
                last_member_at: time(row.last_member_at)?,
                reviewed_at: row.reviewed_at.map(time).transpose()?,
            })
        })
        .collect()
}

async fn cluster_body(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    row: ClusterRow,
) -> Result<SpamCluster, ApiError> {
    cluster_bodies(tx, unit, vec![row])
        .await?
        .pop()
        .ok_or_else(|| ApiError::internal("a cluster without a body"))
}

/// The member as the caller may see it: the name is masked as on the board.
fn member_body(
    state: &AppState,
    ctx: &AuthContext,
    unit: BusinessUnitId,
    row: MemberRow,
) -> Result<SpamClusterMember, ApiError> {
    let display_name = row.candidate_name.and_then(|name| {
        state
            .extensions
            .pii_masker
            .mask(ctx.viewer(), unit, PiiField::FullName, &name)
            .into_option()
    });
    let word = |value: String| serde_json::Value::String(value);
    Ok(SpamClusterMember {
        application_id: row.application_id,
        job: SpamClusterJob {
            id: row.job_id,
            title: row.job_title,
        },
        candidate: SpamMemberCandidate {
            id: row.candidate_id,
            display_name,
        },
        current_stage: SpamMemberStage {
            id: row.stage_id,
            name: row.stage_name,
            default_key: row
                .stage_default_key
                .map(|key| serde_json::from_value(word(key)))
                .transpose()
                .map_err(ApiError::internal)?,
            category: serde_json::from_value(word(row.stage_category))
                .map_err(ApiError::internal)?,
        },
        revision: row.application_revision,
        source: row.source,
        applied_at: time(row.applied_at)?,
        reasons: reasons(&row.reasons)?,
        similarity: row.similarity,
        outcome: row
            .outcome
            .map(|outcome| stored(MemberOutcome::parse(&outcome)).map(Into::into))
            .transpose()?,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterListQuery {
    status: Option<SpamClusterStatus>,
    job_id: Option<Uuid>,
    cursor: Option<String>,
    limit: Option<u32>,
}

/// The unit's clusters in one status, newest `last_member_at` first.
///
/// Requires a user session with `spam.review`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/spam-clusters", tag = "spam",
    operation_id = "listSpamClusters",
    params(
        ("business_unit_id" = String, Path, format = "uuid"),
        ("status" = Option<SpamClusterStatus>, Query, description = "`open` when absent."),
        ("job_id" = Option<String>, Query, format = "uuid", description = "Only clusters with a member in this job."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100),
    ),
    responses(
        (status = 200, description = "Success.", body = SpamClusterList),
        (status = 400, description = "Malformed query or cursor.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, and every API key.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_spam_clusters(
    scope: BusinessUnitScope,
    Path(_): Path<String>,
    query: Result<Query<ClusterListQuery>, QueryRejection>,
) -> Result<Json<SpamClusterList>, ApiError> {
    let unit = reviewer(&scope)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let limit = page_limit(query.limit)?;
    let after = query
        .cursor
        .as_deref()
        .map(decode_cursor)
        .transpose()?
        .map(|cursor| (cursor.at, SpamClusterId::from_uuid(cursor.id)));
    let status = query.status.map_or(ClusterStatus::Open, Into::into);
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let mut rows = clusters::list(
        &mut tx,
        unit,
        status,
        query.job_id.map(JobId::from_uuid),
        after,
        i64::from(limit) + 1,
    )
    .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows
        .last()
        .filter(|_| more)
        .map(|row| {
            Timestamp::from_microsecond(row.last_member_at)
                .map(|at| PageCursor { at, id: row.id }.encode())
        })
        .transpose()
        .map_err(ApiError::internal)?;
    let items = cluster_bodies(&mut tx, unit, rows).await?;
    Ok(Json(SpamClusterList { items, next_cursor }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberQuery {
    cursor: Option<String>,
    limit: Option<u32>,
}

/// A cluster with one page of its members, in the order they joined.
///
/// Requires a user session with `spam.review`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}", tag = "spam",
    operation_id = "getSpamCluster",
    params(
        ("business_unit_id" = String, Path, format = "uuid"),
        ("cluster_id" = String, Path, format = "uuid"),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "Members in the page."),
    ),
    responses(
        (status = 200, description = "Success.", body = SpamClusterDetail),
        (status = 400, description = "Malformed query or cursor.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, and every API key.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_spam_cluster(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_cluster)): Path<(String, String)>,
    query: Result<Query<MemberQuery>, QueryRejection>,
) -> Result<Json<SpamClusterDetail>, ApiError> {
    let unit = reviewer(&scope)?;
    let id = cluster_id(&raw_cluster)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let limit = page_limit(query.limit)?;
    let after = query
        .cursor
        .as_deref()
        .map(decode_cursor)
        .transpose()?
        .map(|cursor| (cursor.at, ApplicationId::from_uuid(cursor.id)));
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let row = clusters::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let cluster = cluster_body(&mut tx, unit, row).await?;
    let mut rows = clusters::members(&mut tx, unit, id, after, i64::from(limit) + 1).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows
        .last()
        .filter(|_| more)
        .map(|row| {
            Timestamp::from_microsecond(row.added_at).map(|at| {
                PageCursor {
                    at,
                    id: row.application_id,
                }
                .encode()
            })
        })
        .transpose()
        .map_err(ApiError::internal)?;
    let members = rows
        .into_iter()
        .map(|row| member_body(&state, &scope.ctx, unit, row))
        .collect::<Result<_, _>>()?;
    Ok(Json(SpamClusterDetail {
        cluster,
        members,
        next_cursor,
    }))
}

fn invalid_reject(message: &'static str) -> ApiError {
    ApiError::Validation(vec![FieldError::new("/reject", message)])
}

fn review_error(error: ReviewError, lock_timeout: std::time::Duration) -> ApiError {
    match error {
        ReviewError::Database(error) => crate::routes::pipeline::application_error(
            ats_core::pipeline::applications::ApplicationError::Database(error),
            lock_timeout,
        ),
        ReviewError::NotFound => ApiError::NotFound,
        ReviewError::InvalidSelection => invalid_reject(
            "Select 1 to 500 different members to confirm spam, and none to dismiss.",
        ),
        ReviewError::NotAMember => {
            invalid_reject("A selected application is not a member of this group.")
        }
        ReviewError::Reviewed => ApiError::SpamClusterReviewed,
        ReviewError::Changed { revision } => ApiError::SpamClusterChanged { revision },
        ReviewError::Move(ats_core::pipeline::bulk::BulkMoveRefusal::Items(items))
            if items.anonymized.is_empty() && !items.stale.is_empty() =>
        {
            crate::routes::pipeline::bulk_stage_conflict(items.stale, items.offer_live)
        }
        ReviewError::Move(refusal) => {
            crate::routes::pipeline::bulk_move_error(refusal.into(), lock_timeout)
        }
    }
}

/// Confirms a cluster as spam, rejecting the selected members, or dismisses it. It is all or
/// nothing: a refused member refuses the whole review.
///
/// Requires a user session with `spam.review`, plus `applications.manage` to reject.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}/review", tag = "spam",
    operation_id = "reviewSpamCluster",
    params(("business_unit_id" = String, Path, format = "uuid"), ("cluster_id" = String, Path, format = "uuid")),
    request_body = ReviewSpamCluster,
    responses(
        (status = 200, description = "Success.", body = SpamClusterReviewResult),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, and every API key.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "spam-cluster-changed with the current revision, spam-cluster-reviewed, stage-conflict with all stale members in items and any live offer holds in offers, or offer-live with all holds when no member is stale.", body = SpamClusterReviewConflict, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "A selection that does not fit the decision, or an application that is not a member.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn review_spam_cluster(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_cluster)): Path<(String, String)>,
    ApiJson(request): ApiJson<ReviewSpamCluster>,
) -> Result<Json<SpamClusterReviewResult>, ApiError> {
    let unit = reviewer(&scope)?;
    if !request.reject.is_empty() {
        scope
            .ctx
            .require_in(unit, UnitPermission::ApplicationsManage)?;
    }
    let cluster = cluster_id(&raw_cluster)?;
    let reviewed_by = scope
        .ctx
        .user_id()
        .ok_or_else(|| ApiError::internal("a spam review without a user"))?;
    let queue = state.stage_entry_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let input = Review {
        cluster,
        decision: request.decision.into(),
        revision: request.revision,
        reject: request
            .reject
            .into_iter()
            .map(|selection| Selection {
                application: ApplicationId::from_uuid(selection.application_id),
                from_stage: PipelineStageId::from_uuid(selection.from_stage_id),
                expected_revision: selection.expected_revision,
            })
            .collect(),
        reviewed_by,
        trace_id: TraceId::parse(trace_id(&request_id)),
        at: state.clock.now(),
    };
    let reviewed = review::review(&mut tx, unit, input, queue)
        .await
        .map_err(|error| review_error(error, state.lock_timeout))?;
    let cluster = cluster_body(&mut tx, unit, reviewed.cluster).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok(Json(SpamClusterReviewResult {
        cluster,
        rejected: reviewed
            .rejected
            .into_iter()
            .map(ApplicationId::as_uuid)
            .collect(),
        kept: reviewed
            .kept
            .into_iter()
            .map(ApplicationId::as_uuid)
            .collect(),
        bulk_move_ids: reviewed.bulk_move_ids,
    }))
}

/// How many open clusters touch a job, for the board's banner.
///
/// Requires `applications.manage`, so an external client never learns of it.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/spam-summary", tag = "spam",
    operation_id = "getJobSpamSummary",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = SpamSummary),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_job_spam_summary(
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
) -> Result<Json<SpamSummary>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    let job = Uuid::parse_str(&raw_job)
        .map(JobId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    repo::jobs::get(&mut tx, unit, job)
        .await?
        .ok_or(ApiError::NotFound)?;
    let summary = clusters::job_summary(&mut tx, unit, job).await?;
    Ok(Json(SpamSummary {
        open_clusters: summary.open_clusters,
        applications_in_open_clusters: summary.applications_in_open_clusters,
        can_review: scope
            .ctx
            .require_in(unit, UnitPermission::SpamReview)
            .is_ok(),
    }))
}
