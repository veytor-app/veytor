//! The only reader of submitted scorecard content. Resolve the reader from the authenticated
//! principal and the live panel under the candidate lock.

pub mod panel;
pub(crate) mod provider;
pub mod submission;

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sqlx::types::Json;
use uuid::Uuid;

use crate::auth::{
    UserStatus,
    permissions::{Permissions, UnitPermission},
    sessions::StaffPrincipal,
};
use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, PipelineStageId, ScorecardSubmissionId,
    UserId,
};
use crate::jobs::ScorecardAttribute;
use crate::repo::{self, applications::MoveRow, candidates::Candidate, from_micros, tenant_sql};
use crate::tenancy::TenantTx;

use super::{
    Rating, Recommendation, ScorecardError,
    statuses::{self, PanelMember, PanelRow, PanelUser, Status},
    templates::{self, Template},
};

#[derive(Serialize, utoipa::ToSchema)]
pub struct ScorecardCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: CandidateId,
    #[schema(required = true)]
    pub full_name: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ScorecardJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: JobId,
    pub title: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ApplicationScorecards {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: ApplicationId,
    pub candidate: ScorecardCandidate,
    pub job: ScorecardJob,
    pub stages: Vec<StageScorecards>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct StageScorecards {
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: PipelineStageId,
    #[schema(required = true)]
    pub template: Option<Template>,
    pub panel: Vec<PanelMember>,
    pub locked: bool,
    pub submissions: Vec<VisibleSubmission>,
}

/// Submitted content can be constructed only after the blind rule permits its reader.
#[derive(Serialize, utoipa::ToSchema)]
pub struct VisibleSubmission {
    #[schema(value_type = String, format = "uuid")]
    id: ScorecardSubmissionId,
    #[schema(value_type = String, format = "uuid")]
    application_id: ApplicationId,
    #[schema(value_type = String, format = "uuid")]
    stage_id: PipelineStageId,
    interviewer: PanelUser,
    template_snapshot: Vec<ScorecardAttribute>,
    ratings: Vec<Rating>,
    recommendation: Recommendation,
    #[schema(required = true)]
    notes: Option<String>,
    #[schema(format = "date-time")]
    submitted_at: String,
}

#[derive(sqlx::FromRow)]
struct ContentRow {
    id: Uuid,
    application_id: Uuid,
    stage_id: Uuid,
    interviewer_user_id: Uuid,
    display_name: String,
    template_snapshot: Json<Vec<ScorecardAttribute>>,
    ratings: Json<Vec<Rating>>,
    recommendation: String,
    notes: Option<String>,
    submitted_at: i64,
}

impl TryFrom<ContentRow> for VisibleSubmission {
    type Error = DbError;

    fn try_from(row: ContentRow) -> Result<Self, DbError> {
        Ok(Self {
            id: ScorecardSubmissionId::from_uuid(row.id),
            application_id: ApplicationId::from_uuid(row.application_id),
            stage_id: PipelineStageId::from_uuid(row.stage_id),
            interviewer: PanelUser {
                id: UserId::from_uuid(row.interviewer_user_id),
                name: row.display_name,
            },
            template_snapshot: row.template_snapshot.0,
            ratings: row.ratings.0,
            recommendation: Recommendation::parse(&row.recommendation)?,
            notes: row.notes,
            submitted_at: from_micros(row.submitted_at).to_string(),
        })
    }
}

const CONTENT: &str = "
SELECT s.id, s.application_id, s.stage_id, s.interviewer_user_id, u.display_name,
    s.template_snapshot, s.ratings, s.recommendation, s.notes,
    (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS submitted_at
FROM scorecard_submissions s
JOIN users u ON u.organization_id = s.organization_id AND u.id = s.interviewer_user_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.application_id = $3
    AND s.status = 'submitted' AND s.stage_id = ANY($4)
ORDER BY s.stage_id, s.submitted_at, s.id";

async fn content(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
    stages: &[Uuid],
) -> Result<Vec<VisibleSubmission>, DbError> {
    if stages.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<ContentRow> = sqlx::query_as(&tenant_sql(CONTENT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .bind(stages)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(VisibleSubmission::try_from).collect()
}

pub(super) async fn user_permissions(
    tx: &mut TenantTx,
    user: UserId,
) -> Result<Option<Permissions>, DbError> {
    let Some(user_record) = repo::users::get(tx, user).await? else {
        return Ok(None);
    };
    if user_record.status != UserStatus::Active {
        return Ok(None);
    }
    let memberships = repo::memberships::for_user(tx, user).await?;
    Ok(Some(Permissions::for_user(
        user_record.org_role,
        &memberships,
    )))
}

pub(super) async fn staff_permissions(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    principal: &StaffPrincipal,
) -> Result<Permissions, ScorecardError> {
    if principal.organization_id() != tx.organization_id() {
        return Err(ScorecardError::NotFound);
    }
    let permissions = user_permissions(tx, principal.user_id())
        .await?
        .ok_or(ScorecardError::Forbidden)?;
    if !permissions.has_in(unit, UnitPermission::BusinessUnitRead) {
        return Err(ScorecardError::NotFound);
    }
    Ok(permissions)
}

/// Resolve the immutable candidate reference, then take the candidate lock before application
/// or scorecard locks. All scorecard writers use the same order.
async fn lock_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
    write: bool,
) -> Result<(Candidate, MoveRow), ScorecardError> {
    let candidate = repo::applications::candidate_of(tx, unit, application.as_uuid())
        .await?
        .ok_or(ScorecardError::NotFound)?;
    let candidate = if write {
        repo::candidates::get_for_update(tx, unit, candidate).await?
    } else {
        repo::candidates::get_for_share(tx, unit, candidate).await?
    }
    .ok_or(ScorecardError::NotFound)?;
    if write && candidate.is_anonymized() {
        return Err(ScorecardError::Anonymized);
    }
    let app = repo::applications::move_rows(tx, unit, &[application.as_uuid()], write)
        .await?
        .pop()
        .ok_or(ScorecardError::NotFound)?;
    Ok((candidate, app))
}

#[derive(Clone, Copy)]
struct StageAccess {
    visible: bool,
    locked: bool,
}

fn stage_access(own: Option<Status>, read_all: bool, has_submissions: bool) -> StageAccess {
    match own {
        Some(Status::Requested) => StageAccess {
            visible: false,
            locked: true,
        },
        Some(Status::Submitted) => StageAccess {
            visible: true,
            locked: false,
        },
        None => StageAccess {
            visible: read_all,
            locked: !read_all && has_submissions,
        },
    }
}

struct Viewer {
    visible_stages: Vec<Uuid>,
}

async fn staff_viewer(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    principal: &StaffPrincipal,
    application: ApplicationId,
) -> Result<Viewer, ScorecardError> {
    if principal.organization_id() != tx.organization_id() {
        return Err(ScorecardError::NotFound);
    }
    lock_application(tx, unit, application, false).await?;
    let permissions = staff_permissions(tx, unit, principal).await?;
    let panel = statuses::panel(tx, unit, application).await?;
    let read_all = permissions.has_in(unit, UnitPermission::ScorecardsReadAll);
    let panel_access = permissions.has_in(unit, UnitPermission::InterviewsFeedbackWrite)
        && panel.iter().any(|row| row.user() == principal.user_id());
    if !read_all && !panel_access {
        return Err(
            if permissions.has_in(unit, UnitPermission::ApplicationsRead) {
                ScorecardError::Forbidden
            } else {
                ScorecardError::NotFound
            },
        );
    }
    let stages: BTreeSet<_> = panel.iter().map(PanelRow::stage).collect();
    let mut visible_stages = Vec::new();
    for stage in stages {
        let own = panel
            .iter()
            .find(|row| row.stage() == stage && row.user() == principal.user_id())
            .map(PanelRow::status)
            .transpose()?;
        if stage_access(own, read_all, false).visible {
            visible_stages.push(stage.as_uuid());
        }
    }
    Ok(Viewer { visible_stages })
}

/// The caller cannot supply a viewer or permissions; it supplies only the authenticated staff
/// principal. The candidate lock is retained until the caller commits or rolls back.
pub async fn visible_for(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    principal: &StaffPrincipal,
    application: ApplicationId,
) -> Result<Vec<VisibleSubmission>, ScorecardError> {
    let viewer = staff_viewer(tx, unit, principal, application).await?;
    Ok(content(tx, unit, application, &viewer.visible_stages).await?)
}

pub async fn view(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    principal: &StaffPrincipal,
    application: ApplicationId,
) -> Result<ApplicationScorecards, ScorecardError> {
    let visible = visible_for(tx, unit, principal, application).await?;
    // The visibility call retains the candidate lock, so the panel cannot change between
    // the content read and the status read. Derive the lock indicator from what was returned.
    let (candidate, app) = lock_application(tx, unit, application, false).await?;
    let job = repo::jobs::get(tx, unit, JobId::from_uuid(app.job_id))
        .await?
        .ok_or(ScorecardError::NotFound)?;
    let mut templates: BTreeMap<_, _> = templates::for_job(tx, unit, job.id)
        .await?
        .into_iter()
        .map(|template| (template.stage_id, template))
        .collect();
    let mut submissions: BTreeMap<PipelineStageId, Vec<VisibleSubmission>> = BTreeMap::new();
    for row in visible {
        submissions.entry(row.stage_id).or_default().push(row);
    }
    let mut panel: BTreeMap<PipelineStageId, Vec<PanelMember>> = BTreeMap::new();
    for row in statuses::panel(tx, unit, application).await? {
        panel
            .entry(row.stage())
            .or_default()
            .push(row.into_member()?);
    }
    let stage_ids: BTreeSet<_> = templates.keys().chain(panel.keys()).copied().collect();
    let stages = stage_ids
        .into_iter()
        .map(|stage_id| {
            let panel = panel.remove(&stage_id).unwrap_or_default();
            let submissions = submissions.remove(&stage_id).unwrap_or_default();
            let own = panel
                .iter()
                .find(|member| member.user.id == principal.user_id())
                .map(|member| member.status);
            let has_submissions = panel
                .iter()
                .any(|member| member.status == Status::Submitted);
            StageScorecards {
                stage_id,
                template: templates.remove(&stage_id),
                panel,
                locked: stage_access(own, !submissions.is_empty(), has_submissions).locked,
                submissions,
            }
        })
        .collect();
    Ok(ApplicationScorecards {
        application_id: application,
        candidate: ScorecardCandidate {
            id: candidate.id,
            full_name: candidate.full_name,
        },
        job: ScorecardJob {
            id: job.id,
            title: job.content.title,
        },
        stages,
    })
}
