//! Status-only access to scorecard rows. No evaluation content is read here.

use serde::Serialize;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, PipelineStageId, UserId};
use crate::repo::{from_micros, tenant_sql};
use crate::tenancy::TenantTx;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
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

#[derive(Serialize)]
pub struct PanelUser {
    pub id: UserId,
    pub name: String,
}

#[derive(Serialize)]
pub struct PanelMember {
    pub user: PanelUser,
    pub status: Status,
    pub requested_at: String,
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

const PANEL: &str = "
SELECT s.stage_id, s.interviewer_user_id, u.display_name, s.status,
    (extract(epoch FROM s.requested_at) * 1000000)::bigint AS requested_at,
    (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS submitted_at
FROM scorecard_submissions s
JOIN users u ON u.organization_id = s.organization_id AND u.id = s.interviewer_user_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.application_id = $3
ORDER BY s.stage_id, s.interviewer_user_id";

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
