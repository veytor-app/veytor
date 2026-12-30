//! Status-only access to scorecard rows. No evaluation content is read here.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    ScorecardError, invalid,
    visibility::{self, ScorecardCandidate, ScorecardJob},
};
use crate::auth::{permissions::UnitPermission, sessions::StaffPrincipal};
use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, PipelineStageId, UserId};
use crate::ids::{CandidateId, JobId, ScorecardSubmissionId};
use crate::repo::{from_micros, tenant_sql};
use crate::tenancy::TenantTx;

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ScorecardStatus)]
pub enum Status {
    Requested,
    Submitted,
}

impl Status {
    pub(super) fn parse(value: &str) -> Result<Self, DbError> {
        match value {
            "requested" => Ok(Self::Requested),
            "submitted" => Ok(Self::Submitted),
            _ => Err(DbError::Query("invalid scorecard status".into())),
        }
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PanelUser {
    #[schema(value_type = String, format = "uuid")]
    pub id: UserId,
    pub name: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PanelMember {
    pub user: PanelUser,
    pub status: Status,
    #[schema(format = "date-time")]
    pub requested_at: String,
    #[schema(format = "date-time", required = true)]
    pub submitted_at: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(super) struct PanelRow {
    pub stage_id: Uuid,
    pub interviewer_user_id: Uuid,
    pub display_name: String,
    pub status: String,
    pub requested_at: i64,
    pub submitted_at: Option<i64>,
}

impl PanelRow {
    pub fn user(&self) -> UserId {
        UserId::from_uuid(self.interviewer_user_id)
    }

    pub fn stage(&self) -> PipelineStageId {
        PipelineStageId::from_uuid(self.stage_id)
    }

    pub fn status(&self) -> Result<Status, DbError> {
        Status::parse(&self.status)
    }

    pub fn into_member(self) -> Result<PanelMember, DbError> {
        let status = self.status()?;
        Ok(PanelMember {
            user: PanelUser {
                id: self.user(),
                name: self.display_name,
            },
            status,
            requested_at: from_micros(self.requested_at).to_string(),
            submitted_at: self.submitted_at.map(|at| from_micros(at).to_string()),
        })
    }
}

/// The parameters of the feedback metrics of the analytics dashboard (spec §7.6): the scope,
/// and the period and `as_of` in microseconds since the epoch.
pub(crate) struct FeedbackScope {
    pub organization: Uuid,
    pub units: Vec<Uuid>,
    pub from: i64,
    pub end: i64,
    pub as_of: i64,
}

/// The requests, submissions, and overdue feedback of one job, or of all of them.
#[derive(sqlx::FromRow)]
pub(crate) struct FeedbackRow {
    /// `None` in the row of the totals, which is first.
    pub job_id: Option<Uuid>,
    pub title: Option<String>,
    pub requested: i64,
    pub submitted: i64,
    pub within_sla_rate: Option<String>,
    pub within_sla: i64,
    pub overdue: i64,
}

/// The hours from request to submission of the period's submissions.
#[derive(sqlx::FromRow)]
pub(crate) struct FeedbackLatency {
    pub n: i64,
    pub median: Option<String>,
    pub mean: Option<String>,
}

pub(crate) const FEEDBACK_BY_JOB: &str = r#"
WITH counted AS (
    SELECT job_id,
           count(*) FILTER (WHERE requested_at >= to_timestamp($3::float8 / 1000000)
               AND requested_at < to_timestamp($4::float8 / 1000000)
               AND requested_at <= to_timestamp($5::float8 / 1000000)) AS requested,
           count(*) FILTER (WHERE status = 'submitted'
               AND submitted_at >= to_timestamp($3::float8 / 1000000)
               AND submitted_at < to_timestamp($4::float8 / 1000000)
               AND submitted_at <= to_timestamp($5::float8 / 1000000)) AS submitted,
           count(*) FILTER (WHERE status = 'submitted'
               AND submitted_at >= to_timestamp($3::float8 / 1000000)
               AND submitted_at < to_timestamp($4::float8 / 1000000)
               AND submitted_at <= to_timestamp($5::float8 / 1000000)
               AND floor(extract(epoch FROM submitted_at) - extract(epoch FROM requested_at))
                   <= $6::int * 3600) AS within_sla,
           count(*) FILTER (WHERE status = 'requested'
               AND requested_at + $6::int * interval '1 hour'
                   < to_timestamp($5::float8 / 1000000)) AS overdue
    FROM scorecard_submissions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
    GROUP BY GROUPING SETS ((job_id), ())
)
SELECT c.job_id, j.title, c.requested, c.submitted,
       veytor_round2(c.within_sla * 100, c.submitted) AS within_sla_rate, c.within_sla, c.overdue
FROM counted c
LEFT JOIN jobs j ON j.organization_id = $1 AND j.business_unit_id = ANY($2) AND j.id = c.job_id
WHERE c.job_id IS NULL OR c.requested + c.submitted + c.overdue > 0
ORDER BY c.job_id IS NOT NULL, c.requested DESC, j.title COLLATE "C", c.job_id
LIMIT 501"#;

pub(crate) const FEEDBACK_LATENCY: &str = r#"
SELECT n, veytor_round2(sorted[(n + 1) / 2] + sorted[n / 2 + 1], 2 * 3600) AS median,
       veytor_round2(total, n * 3600) AS mean
FROM (
    SELECT array_agg(seconds ORDER BY seconds) AS sorted, count(*) AS n, sum(seconds) AS total
    FROM (
        SELECT floor(extract(epoch FROM submitted_at) - extract(epoch FROM requested_at)) AS seconds
        FROM scorecard_submissions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'submitted'
          AND submitted_at >= to_timestamp($3::float8 / 1000000)
          AND submitted_at < to_timestamp($4::float8 / 1000000)
          AND submitted_at <= to_timestamp($5::float8 / 1000000)
    ) latencies
) d"#;

pub(crate) async fn feedback_by_job(
    conn: &mut PgConnection,
    scope: &FeedbackScope,
    sla_hours: u16,
) -> Result<Vec<FeedbackRow>, sqlx::Error> {
    sqlx::query_as(&tenant_sql(FEEDBACK_BY_JOB))
        .bind(scope.organization)
        .bind(&scope.units)
        .bind(scope.from)
        .bind(scope.end)
        .bind(scope.as_of)
        .bind(i32::from(sla_hours))
        .fetch_all(conn)
        .await
}

pub(crate) async fn feedback_latency(
    conn: &mut PgConnection,
    scope: &FeedbackScope,
) -> Result<FeedbackLatency, sqlx::Error> {
    sqlx::query_as(&tenant_sql(FEEDBACK_LATENCY))
        .bind(scope.organization)
        .bind(&scope.units)
        .bind(scope.from)
        .bind(scope.end)
        .bind(scope.as_of)
        .fetch_one(conn)
        .await
}

const PANEL: &str = "
SELECT s.stage_id, s.interviewer_user_id, u.display_name, s.status,
    (extract(epoch FROM s.requested_at) * 1000000)::bigint AS requested_at,
    (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS submitted_at
FROM scorecard_submissions s
JOIN users u ON u.organization_id = s.organization_id AND u.id = s.interviewer_user_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.application_id = $3
ORDER BY s.stage_id, u.display_name COLLATE \"C\", s.interviewer_user_id";

pub(super) async fn panel(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<Vec<PanelRow>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(PANEL))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}

/// Recount across every stage under the application lock, in the writer's transaction.
const RECOUNT: &str = "
UPDATE applications a
SET scorecards_requested = counts.requested,
    scorecards_submitted = counts.submitted
FROM (
    SELECT count(id) FILTER (WHERE status = 'requested') AS requested,
           count(id) FILTER (WHERE status = 'submitted') AS submitted
    FROM scorecard_submissions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
) counts
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3";

pub(super) async fn recount(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(RECOUNT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Submitted => "submitted",
        }
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RequestStage {
    #[schema(value_type = String, format = "uuid")]
    pub id: PipelineStageId,
    #[schema(required = true)]
    pub default_key: Option<String>,
    #[schema(required = true)]
    pub name: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ScorecardRequest {
    #[schema(value_type = String, format = "uuid")]
    pub id: ScorecardSubmissionId,
    #[schema(value_type = String, format = "uuid")]
    pub application_id: ApplicationId,
    pub candidate: ScorecardCandidate,
    pub job: ScorecardJob,
    pub stage: RequestStage,
    pub status: Status,
    #[schema(format = "date-time")]
    pub requested_at: String,
    #[schema(format = "date-time", required = true)]
    pub submitted_at: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ScorecardRequestPage {
    pub items: Vec<ScorecardRequest>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RequestRow {
    id: Uuid,
    application_id: Uuid,
    candidate_id: Uuid,
    full_name: Option<String>,
    job_id: Uuid,
    title: String,
    stage_id: Uuid,
    default_key: Option<String>,
    name: Option<String>,
    status: String,
    requested_at: i64,
    submitted_at: Option<i64>,
}

impl RequestRow {
    fn cursor(&self) -> String {
        let mut bytes = [0; 24];
        bytes[..8].copy_from_slice(&self.requested_at.to_be_bytes());
        bytes[8..].copy_from_slice(self.id.as_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn into_request(self) -> Result<ScorecardRequest, DbError> {
        Ok(ScorecardRequest {
            id: ScorecardSubmissionId::from_uuid(self.id),
            application_id: ApplicationId::from_uuid(self.application_id),
            candidate: ScorecardCandidate {
                id: CandidateId::from_uuid(self.candidate_id),
                full_name: self.full_name,
            },
            job: ScorecardJob {
                id: JobId::from_uuid(self.job_id),
                title: self.title,
            },
            stage: RequestStage {
                id: PipelineStageId::from_uuid(self.stage_id),
                default_key: self.default_key,
                name: self.name,
            },
            status: Status::parse(&self.status)?,
            requested_at: from_micros(self.requested_at).to_string(),
            submitted_at: self.submitted_at.map(|at| from_micros(at).to_string()),
        })
    }
}

fn parse_cursor(cursor: &str) -> Result<(i64, Uuid), ScorecardError> {
    let bytes: [u8; 24] = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| ScorecardError::MalformedCursor)?
        .try_into()
        .map_err(|_| ScorecardError::MalformedCursor)?;
    let micros = i64::from_be_bytes(bytes[..8].try_into().expect("eight bytes"));
    // Reject a cursor whose timestamp could not be emitted by the service: none is older than
    // 1970, and PostgreSQL does not hold the earliest times `Timestamp` does.
    if micros < 0 || jiff::Timestamp::from_microsecond(micros).is_err() {
        return Err(ScorecardError::MalformedCursor);
    }
    let id = Uuid::from_bytes(bytes[8..].try_into().expect("sixteen bytes"));
    Ok((micros, id))
}

const REQUESTS: &str = "
SELECT s.id, s.application_id, a.candidate_id, c.full_name, s.job_id, j.title,
    s.stage_id, stage.default_key, stage.name, s.status,
    (extract(epoch FROM s.requested_at) * 1000000)::bigint AS requested_at,
    (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS submitted_at
FROM scorecard_submissions s
JOIN applications a ON (a.organization_id, a.business_unit_id, a.job_id, a.id) =
    (s.organization_id, s.business_unit_id, s.job_id, s.application_id)
JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
    (a.organization_id, a.business_unit_id, a.candidate_id)
JOIN jobs j ON (j.organization_id, j.business_unit_id, j.id) =
    (s.organization_id, s.business_unit_id, s.job_id)
JOIN pipeline_stages stage ON (stage.organization_id, stage.business_unit_id, stage.job_id, stage.id) =
    (s.organization_id, s.business_unit_id, s.job_id, s.stage_id)
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.interviewer_user_id = $3
    AND ($4::text IS NULL OR s.status = $4)
    AND ($5::bigint IS NULL OR (s.requested_at, s.id) <
       (to_timestamp($5::bigint / 1000000) + ($5 % 1000000) * interval '1 microsecond', $6))
ORDER BY s.requested_at DESC, s.id DESC
LIMIT $7";

/// A staff member's own requests. The query never reads evaluation content and the caller
/// cannot choose another user ID.
pub async fn list_requests(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    principal: &StaffPrincipal,
    status: Option<Status>,
    cursor: Option<&str>,
    limit: i64,
) -> Result<ScorecardRequestPage, ScorecardError> {
    let permissions = visibility::staff_permissions(tx, unit, principal).await?;
    if !permissions.has_in(unit, UnitPermission::InterviewsFeedbackWrite) {
        return Err(ScorecardError::Forbidden);
    }
    if !(1..=100).contains(&limit) {
        return Err(ScorecardError::Invalid(vec![invalid(
            "/limit",
            "pagination.limit",
            "Enter a limit between 1 and 100.",
        )]));
    }
    let cursor = cursor.map(parse_cursor).transpose()?;
    let mut rows: Vec<RequestRow> = sqlx::query_as(&tenant_sql(REQUESTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(principal.user_id().as_uuid())
        .bind(status.map(Status::as_str))
        .bind(cursor.map(|cursor| cursor.0))
        .bind(cursor.map(|cursor| cursor.1))
        .bind(limit + 1)
        .fetch_all(tx.conn())
        .await?;
    let limit = limit as usize;
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let next_cursor = if has_more {
        rows.last().map(RequestRow::cursor)
    } else {
        None
    };
    let items = rows
        .into_iter()
        .map(RequestRow::into_request)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ScorecardRequestPage { items, next_cursor })
}
