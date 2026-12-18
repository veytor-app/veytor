//! Candidate-data registry provider. The audience determines the scorecard view; erasure holds
//! the candidate lock before touching application counters or evaluation rows.

use serde::Serialize;
use serde_json::{Map, json};
use sqlx::types::Json;
use uuid::Uuid;

use crate::ai::ManualClock;
use crate::db::DbError;
use crate::ids::{ApplicationId, PipelineStageId};
use crate::portal::{PortalAccess, PortalPrincipal};
use crate::privacy::ExportAudience;
use crate::privacy::registry::{CandidateDataProvider, CandidateRef, ExportSection, PrivacyError};
use crate::repo::{self, from_micros, tenant_sql};
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

use super::{Rating, Recommendation, VisibleSubmission, visible_for};
use crate::scorecards::{
    ScorecardError,
    statuses::{self, Status},
};

pub(crate) struct Scorecards;

pub(crate) static PROVIDER: Scorecards = Scorecards;

/// A candidate's export has no interviewer identity. Only the visibility module can build
/// the candidate viewer or this content type.
///
/// ```compile_fail
/// use ats_core::scorecards::visibility::provider::CandidateViewer;
/// fn forge() -> CandidateViewer { todo!() }
/// ```
#[derive(Serialize, utoipa::ToSchema)]
pub struct ExportedSubmission {
    #[schema(value_type = String, format = "uuid")]
    application_id: ApplicationId,
    #[schema(value_type = String, format = "uuid")]
    stage_id: PipelineStageId,
    stage: String,
    job_title: String,
    #[schema(format = "date-time")]
    submitted_at: String,
    ratings: Vec<Rating>,
    recommendation: Recommendation,
    notes: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ExportRow {
    application_id: Uuid,
    stage_id: Uuid,
    stage: String,
    job_title: String,
    submitted_at: i64,
    ratings: Json<Vec<Rating>>,
    recommendation: String,
    notes: Option<String>,
}

impl TryFrom<ExportRow> for ExportedSubmission {
    type Error = DbError;

    fn try_from(row: ExportRow) -> Result<Self, DbError> {
        Ok(Self {
            application_id: ApplicationId::from_uuid(row.application_id),
            stage_id: PipelineStageId::from_uuid(row.stage_id),
            stage: row.stage,
            job_title: row.job_title,
            submitted_at: from_micros(row.submitted_at).to_string(),
            ratings: row.ratings.0,
            recommendation: Recommendation::parse(&row.recommendation)?,
            notes: row.notes,
        })
    }
}

struct CandidateViewer {
    reference: CandidateRef,
}

impl CandidateViewer {
    async fn resolve(
        tx: &mut TenantTx,
        reference: &CandidateRef,
        principal: &PortalPrincipal,
    ) -> Result<Self, PrivacyError> {
        if principal.organization_id() != tx.organization_id()
            || principal.business_unit_id != reference.business_unit_id
            || principal.candidate_id != reference.candidate_id
        {
            return Err(PrivacyError::NotFound);
        }
        // The authenticated binding is also checked inside this transaction. A different
        // candidate reference cannot use a live portal credential as an export capability.
        if !repo::portal::session_is_current(
            tx,
            principal,
            PortalAccess::Write,
            &ManualClock::new(reference.at),
        )
        .await?
        {
            return Err(PrivacyError::NotFound);
        }
        Ok(Self {
            reference: *reference,
        })
    }
}

const CANDIDATE_CONTENT: &str = "
SELECT s.application_id, s.stage_id,
    COALESCE(stage.name, initcap(stage.default_key COLLATE \"C\")) AS stage,
    j.title AS job_title,
    (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS submitted_at,
    s.ratings, s.recommendation, s.notes
FROM scorecard_submissions s
JOIN applications a ON (a.organization_id, a.business_unit_id, a.job_id, a.id) =
    (s.organization_id, s.business_unit_id, s.job_id, s.application_id)
JOIN pipeline_stages stage ON (stage.organization_id, stage.business_unit_id, stage.job_id, stage.id) =
    (s.organization_id, s.business_unit_id, s.job_id, s.stage_id)
JOIN jobs j ON (j.organization_id, j.business_unit_id, j.id) =
    (s.organization_id, s.business_unit_id, s.job_id)
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND a.candidate_id = $3
    AND s.status = 'submitted'
ORDER BY s.application_id, s.stage_id, s.submitted_at, s.id";

async fn candidate_content(
    tx: &mut TenantTx,
    viewer: CandidateViewer,
) -> Result<Vec<ExportedSubmission>, DbError> {
    let rows: Vec<ExportRow> = sqlx::query_as(&tenant_sql(CANDIDATE_CONTENT))
        .bind(tx.organization_id().as_uuid())
        .bind(viewer.reference.business_unit_id.as_uuid())
        .bind(viewer.reference.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(ExportedSubmission::try_from).collect()
}

#[derive(Serialize)]
struct OmittedStage {
    stage_id: PipelineStageId,
    reason: &'static str,
}

async fn staff_content(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    principal: &crate::auth::sessions::StaffPrincipal,
) -> Result<(Vec<VisibleSubmission>, Vec<OmittedStage>), PrivacyError> {
    if tx.organization_id() != principal.organization_id() {
        return Err(PrivacyError::NotFound);
    }
    repo::candidates::get_for_share(tx, reference.business_unit_id, reference.candidate_id)
        .await?
        .ok_or(PrivacyError::NotFound)?;
    let applications =
        repo::applications::for_candidate(tx, reference.business_unit_id, reference.candidate_id)
            .await?;
    let mut content = Vec::new();
    let mut omitted = Vec::new();
    for application in applications {
        let application = ApplicationId::from_uuid(application.id);
        match visible_for(tx, reference.business_unit_id, principal, application).await {
            Ok(submissions) => content.extend(submissions),
            Err(ScorecardError::NotFound | ScorecardError::Forbidden) => continue,
            Err(ScorecardError::Database(error)) => return Err(error.into()),
            Err(_) => {
                return Err(DbError::Query("unexpected scorecard visibility result".into()).into());
            }
        }
        for row in statuses::panel(tx, reference.business_unit_id, application).await? {
            if row.user() == principal.user_id() && row.status()? == Status::Requested {
                omitted.push(OmittedStage {
                    stage_id: row.stage(),
                    reason: "blind_review_pending",
                });
            }
        }
    }
    Ok((content, omitted))
}

const ERASE_REQUESTED: &str = "
DELETE FROM scorecard_submissions s
USING applications a
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
    AND a.organization_id = s.organization_id AND a.business_unit_id = s.business_unit_id
    AND a.id = s.application_id AND a.candidate_id = $3
    AND s.status = 'requested'";

const ERASE_NOTES: &str = "
UPDATE scorecard_submissions s
SET notes = NULL,
    ratings = (SELECT COALESCE(jsonb_agg(rating.value - 'note' ORDER BY rating.ordinality), '[]'::jsonb)
               FROM jsonb_array_elements(s.ratings) WITH ORDINALITY AS rating(value, ordinality))
FROM applications a
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
    AND a.organization_id = s.organization_id AND a.business_unit_id = s.business_unit_id
    AND a.id = s.application_id AND a.candidate_id = $3
    AND s.status = 'submitted'";

const CLEAR_REQUESTED_COUNTERS: &str = "
UPDATE applications SET scorecards_requested = 0
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";

impl CandidateDataProvider for Scorecards {
    fn tables(&self) -> &'static [&'static str] {
        &["scorecard_submissions"]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        audience: &'a ExportAudience,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let section = match audience {
                ExportAudience::Candidate(principal) => {
                    let viewer = CandidateViewer::resolve(tx, reference, principal).await?;
                    let submissions = candidate_content(tx, viewer).await?;
                    json!({ "submissions": submissions, "omitted_stages": [] })
                }
                ExportAudience::Staff(principal) => {
                    let (submissions, omitted) = staff_content(tx, reference, principal).await?;
                    json!({ "submissions": submissions, "omitted_stages": omitted })
                }
            };
            Ok(Map::from_iter([("scorecards".into(), section)]))
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            let unit = reference.business_unit_id;
            let candidate = reference.candidate_id;
            // The registry's erasure transaction already holds the candidate lock.
            let applications = repo::applications::for_candidate(tx, unit, candidate).await?;
            let ids: Vec<_> = applications.iter().map(|row| row.id).collect();
            repo::applications::move_rows(tx, unit, &ids, true).await?;
            for statement in [ERASE_REQUESTED, ERASE_NOTES, CLEAR_REQUESTED_COUNTERS] {
                sqlx::query(&tenant_sql(statement))
                    .bind(tx.organization_id().as_uuid())
                    .bind(unit.as_uuid())
                    .bind(candidate.as_uuid())
                    .execute(tx.conn())
                    .await
                    .map_err(DbError::from)?;
            }
            Ok(Vec::new())
        })
    }
}
