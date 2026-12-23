//! Panel writes. The candidate and application locks serialize the blind-rule check with
//! submission and erasure.

use std::collections::BTreeSet;

use crate::auth::permissions::UnitPermission;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, UserId};
use crate::pipeline::events::{self as pipeline_events, EventKind, NewEvent};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{self, candidates::CreatedBy, micros, tenant_sql};
use crate::tenancy::TenantTx;
use uuid::Uuid;

use super::{lock_application, user_permissions};
use crate::scorecards::{
    PanelChange, ScorecardError, invalid,
    statuses::{self, PanelMember, Status},
    templates,
};

const REMOVE_REQUESTED: &str = "
DELETE FROM scorecard_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
    AND stage_id = $4 AND status = 'requested' AND interviewer_user_id = ANY($5)";

const ADD_REQUESTED: &str = "
INSERT INTO scorecard_submissions
    (id, organization_id, business_unit_id, job_id, application_id, stage_id,
     interviewer_user_id, status, requested_by, requested_at)
SELECT gen_random_uuid(), $1, $2, $3, $4, $5, user_id, 'requested', $7::jsonb,
    to_timestamp($8::bigint / 1000000) + ($8 % 1000000) * interval '1 microsecond'
FROM unnest($6::uuid[]) AS panel(user_id)";

pub async fn set(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    change: PanelChange,
) -> Result<Vec<PanelMember>, ScorecardError> {
    let (candidate, app) = lock_application(tx, unit, change.application, true).await?;
    let job = JobId::from_uuid(app.job_id);
    if templates::get(tx, unit, job, change.stage).await?.is_none() {
        if repo::pipeline::get_stage(tx, unit, job, change.stage.as_uuid())
            .await?
            .is_none()
        {
            return Err(ScorecardError::NotFound);
        }
        return Err(ScorecardError::Conflict("panel.no_template"));
    }
    let desired: BTreeSet<_> = change.user_ids.iter().copied().collect();
    if desired.len() != change.user_ids.len() || desired.len() > 10 {
        return Err(ScorecardError::Invalid(vec![invalid(
            "/user_ids",
            "panel.invalid_users",
            "Choose at most ten distinct users.",
        )]));
    }

    let previous: Vec<_> = statuses::panel(tx, unit, change.application)
        .await?
        .into_iter()
        .filter(|row| row.stage() == change.stage)
        .collect();
    let existing: BTreeSet<_> = previous.iter().map(|row| row.user()).collect();
    let submitted = previous.iter().any(|row| row.status == "submitted");
    for (index, user) in change.user_ids.iter().enumerate() {
        let Some(permissions) = user_permissions(tx, *user).await? else {
            return Err(no_access(index));
        };
        if !permissions.has_in(unit, UnitPermission::InterviewsFeedbackWrite) {
            return Err(no_access(index));
        }
        if submitted
            && !existing.contains(user)
            && permissions.has_in(unit, UnitPermission::ScorecardsReadAll)
        {
            return Err(ScorecardError::Conflict("panel.already_readable"));
        }
    }

    let added: Vec<UserId> = desired.difference(&existing).copied().collect();
    let mut removed = Vec::new();
    for row in &previous {
        if !desired.contains(&row.user()) && row.status()? == Status::Requested {
            removed.push(row.user());
        }
    }

    if !removed.is_empty() {
        let ids: Vec<Uuid> = removed.iter().map(|id| id.as_uuid()).collect();
        sqlx::query(&tenant_sql(REMOVE_REQUESTED))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(change.application.as_uuid())
            .bind(change.stage.as_uuid())
            .bind(ids)
            .execute(tx.conn())
            .await?;
    }
    if !added.is_empty() {
        let ids: Vec<Uuid> = added.iter().map(|id| id.as_uuid()).collect();
        repo::record_query(ADD_REQUESTED);
        sqlx::query(ADD_REQUESTED)
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(job.as_uuid())
            .bind(change.application.as_uuid())
            .bind(change.stage.as_uuid())
            .bind(ids)
            .bind(change.requested_by.to_json())
            .bind(micros(change.at))
            .execute(tx.conn())
            .await?;
    }
    statuses::recount(tx, unit, change.application).await?;
    if !added.is_empty() || !removed.is_empty() {
        pipeline_events::record(
            tx,
            unit,
            job,
            NewEvent::new(EventKind::PanelChanged)
                .stages([change.stage.as_uuid()])
                .applications([change.application.as_uuid()]),
        )
        .await?;
    }
    let actor = match change.requested_by {
        CreatedBy::User(user) => Actor::User(user),
        CreatedBy::ApiKey(key) => Actor::ApiKey(key),
        CreatedBy::Candidate(candidate) => Actor::Candidate(candidate),
    };
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::ScorecardPanelChanged {
                application_id: change.application.as_uuid(),
                stage_id: change.stage.as_uuid(),
                added,
                removed,
            },
            trace_id: change.trace_id,
            occurred_at: change.at,
        },
    )
    .await?;
    Ok(statuses::panel(tx, unit, change.application)
        .await?
        .into_iter()
        .filter(|row| row.stage() == change.stage)
        .map(|row| row.into_member())
        .collect::<Result<Vec<_>, DbError>>()?)
}

fn no_access(index: usize) -> ScorecardError {
    ScorecardError::Invalid(vec![invalid(
        format!("/user_ids/{index}"),
        "panel.user_without_access",
        "Choose an active user with interview feedback access in this business unit.",
    )])
}
