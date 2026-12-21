//! Final submission, serialized with panel edits, moves and candidate erasure.

use std::collections::BTreeSet;

use sqlx::types::Json;
use uuid::Uuid;

use crate::auth::{permissions::UnitPermission, sessions::StaffPrincipal};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::jobs::ScorecardAttribute;
use crate::pipeline::events::{self as pipeline_events, EventKind, NewEvent};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{self, micros, tenant_sql};
use crate::tenancy::TenantTx;

use super::{ApplicationScorecards, lock_application, staff_permissions, view};
use crate::scorecards::{
    ScorecardError, Submission, invalid,
    statuses::{self, Status},
    templates,
};

const LOCK_REQUEST: &str = "
SELECT id, status FROM scorecard_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
    AND stage_id = $4 AND interviewer_user_id = $5
FOR UPDATE";

const SUBMIT: &str = "
UPDATE scorecard_submissions
SET status = 'submitted', template_snapshot = $6, ratings = $7, recommendation = $8,
    notes = $9, submitted_at = to_timestamp($10::bigint / 1000000)
        + ($10 % 1000000) * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
    AND stage_id = $4 AND interviewer_user_id = $5 AND status = 'requested'";

fn validate(attributes: &[ScorecardAttribute], input: &Submission) -> Result<(), ScorecardError> {
    let mut issues = Vec::new();
    let expected: BTreeSet<_> = attributes.iter().map(|attribute| attribute.id).collect();
    let mut rated = BTreeSet::new();
    for (index, rating) in input.ratings.iter().enumerate() {
        if !expected.contains(&rating.attribute_id) || !rated.insert(rating.attribute_id) {
            issues.push(invalid(
                format!("/ratings/{index}/attribute_id"),
                "scorecard.invalid_attribute",
                "Rate each template attribute once.",
            ));
        }
        if rating
            .note
            .as_deref()
            .is_some_and(|note| note.chars().count() > 1000 || note.contains('\0'))
        {
            issues.push(invalid(
                format!("/ratings/{index}/note"),
                "scorecard.invalid_rating_note",
                "Enter at most 1,000 characters without a NUL character.",
            ));
        }
    }
    if rated != expected {
        issues.push(invalid(
            "/ratings",
            "scorecard.incomplete_ratings",
            "Rate every template attribute.",
        ));
    }
    if input
        .notes
        .as_deref()
        .is_some_and(|notes| notes.chars().count() > 10000 || notes.contains('\0'))
    {
        issues.push(invalid(
            "/notes",
            "scorecard.invalid_notes",
            "Enter at most 10,000 characters without a NUL character.",
        ));
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(ScorecardError::Invalid(issues))
    }
}

pub async fn submit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    principal: &StaffPrincipal,
    input: Submission,
) -> Result<ApplicationScorecards, ScorecardError> {
    if principal.organization_id() != tx.organization_id() {
        return Err(ScorecardError::NotFound);
    }
    let (candidate, app) = lock_application(tx, unit, input.application, true).await?;
    let permissions = staff_permissions(tx, unit, principal).await?;
    if !permissions.has_in(unit, UnitPermission::InterviewsFeedbackWrite) {
        return Err(ScorecardError::Forbidden);
    }
    if repo::pipeline::get_stage(
        tx,
        unit,
        JobId::from_uuid(app.job_id),
        input.stage.as_uuid(),
    )
    .await?
    .is_none()
    {
        return Err(ScorecardError::NotFound);
    }
    let row: Option<(Uuid, String)> = sqlx::query_as(&tenant_sql(LOCK_REQUEST))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(input.application.as_uuid())
        .bind(input.stage.as_uuid())
        .bind(principal.user_id().as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let (id, status) = row.ok_or(ScorecardError::NotPanelist)?;
    if Status::parse(&status)? == Status::Submitted {
        return Err(ScorecardError::AlreadySubmitted);
    }
    let template = templates::get(tx, unit, JobId::from_uuid(app.job_id), input.stage)
        .await?
        .ok_or(ScorecardError::Conflict("panel.no_template"))?;
    validate(&template.attributes, &input)?;

    sqlx::query(&tenant_sql(SUBMIT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(input.application.as_uuid())
        .bind(input.stage.as_uuid())
        .bind(principal.user_id().as_uuid())
        .bind(Json(template.attributes))
        .bind(Json(input.ratings))
        .bind(input.recommendation.as_str())
        .bind(input.notes)
        .bind(micros(input.at))
        .execute(tx.conn())
        .await?;
    statuses::recount(tx, unit, input.application).await?;
    crate::pipeline::applications::record_activity(tx, unit, &candidate, input.at)
        .await
        .map_err(|error| match error {
            crate::pipeline::applications::ApplicationError::Database(error) => {
                ScorecardError::Database(error)
            }
            _ => {
                ScorecardError::Database(DbError::Query("cannot record scorecard activity".into()))
            }
        })?;
    pipeline_events::record(
        tx,
        unit,
        JobId::from_uuid(app.job_id),
        NewEvent::new(EventKind::ScorecardsChanged)
            .stages([input.stage.as_uuid()])
            .applications([input.application.as_uuid()]),
    )
    .await?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::User(principal.user_id()),
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::ScorecardSubmitted {
                application_id: input.application.as_uuid(),
                stage_id: input.stage.as_uuid(),
                submission_id: id,
            },
            trace_id: input.trace_id,
            occurred_at: input.at,
        },
    )
    .await?;
    let mut result = view(tx, unit, principal, input.application).await?;
    result.stages.retain(|stage| stage.stage_id == input.stage);
    Ok(result)
}
