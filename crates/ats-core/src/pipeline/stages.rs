//! Ordered stage changes, serialized on the job as specified in ADR 0008 §1.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, PipelineStageId};
use crate::jobs::JobStatus;
use crate::pipeline::events::{self, EventKind, NewEvent};
use crate::pipeline::position::{self, PositionError};
use crate::repo::pipeline::{self, Stage};
use crate::tenancy::TenantTx;

const MAX_ACTIVE_STAGES: usize = 20;
const HIRED_POSITION: &str = "x";
const MAX_POSITION_LENGTH: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum StageError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    Position(#[from] PositionError),
    #[error("pipeline resource not found")]
    NotFound,
    #[error("stages cannot change in the job's current status")]
    JobState(JobStatus),
    #[error("{0}")]
    Conflict(&'static str),
    #[error("stage name must contain between one and 60 characters")]
    Name,
    #[error("placement must refer to a different active stage of the same job")]
    Placement,
}

/// The versioned representation of a stage-entry automation stored in PostgreSQL.
#[derive(Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Automation {
    SendCandidateEmail {
        id: Uuid,
        subject: String,
        body: String,
    },
    NotifyUsers {
        id: Uuid,
        user_ids: Vec<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

pub struct StagePatch {
    pub name: Option<Option<String>>,
    pub after_stage_id: Option<Option<PipelineStageId>>,
    pub entry_automations: Option<Vec<Automation>>,
    pub expected_entry_automations: Option<Vec<Automation>>,
}

async fn lock_writable_job(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<(), StageError> {
    let status = pipeline::lock_job_for_stage_write(tx, unit, job)
        .await?
        .ok_or(StageError::NotFound)?;
    require_writable_status(status)
}

fn require_writable_status(status: JobStatus) -> Result<(), StageError> {
    if matches!(status, JobStatus::Closed | JobStatus::Filled) {
        return Err(StageError::JobState(status));
    }
    Ok(())
}

fn valid_name(name: &str) -> Result<&str, StageError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err(StageError::Name);
    }
    Ok(name)
}

async fn ordered_active_stages(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Vec<Stage>, DbError> {
    let mut stages = pipeline::list_stages(tx, unit, job, false).await?;
    stages.retain(|stage| stage.category == "active");
    Ok(stages)
}

fn position_at(stages: &[Stage], index: usize) -> Result<String, PositionError> {
    let before = index
        .checked_sub(1)
        .map(|before| stages[before].position.as_str());
    let after = stages
        .get(index)
        .map_or(HIRED_POSITION, |stage| stage.position.as_str());
    position::key_between(before, Some(after))
}

async fn allocate_position(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stages: &mut [Stage],
    after: Option<PipelineStageId>,
    now: Timestamp,
) -> Result<String, StageError> {
    let index = match after {
        Some(after) => match stages.iter().position(|stage| stage.id == after.as_uuid()) {
            Some(index) => index + 1,
            None if pipeline::stage_in_unit(tx, unit, after.as_uuid()).await? => {
                return Err(StageError::Placement);
            }
            None => return Err(StageError::NotFound),
        },
        None => 0,
    };
    let key = position_at(stages, index)?;
    if key.len() <= MAX_POSITION_LENGTH {
        return Ok(key);
    }

    // All reorderable stages fit into the one-character keys before the terminal stages.
    const ACTIVE_KEYS: &[u8] = b"123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvw";
    let spacing = ACTIVE_KEYS.len() / (stages.len() + 1);
    for (index, stage) in stages.iter_mut().enumerate() {
        stage.position = char::from(ACTIVE_KEYS[(index + 1) * spacing - 1]).to_string();
    }
    let ids: Vec<_> = stages.iter().map(|stage| stage.id).collect();
    let keys: Vec<_> = stages.iter().map(|stage| stage.position.clone()).collect();
    pipeline::rebalance(tx, unit, job, &ids, &keys, now).await?;
    Ok(position_at(stages, index)?)
}

pub async fn create(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    name: &str,
    after: Option<PipelineStageId>,
    now: Timestamp,
) -> Result<Stage, StageError> {
    let (stage, _) = create_idempotent(tx, unit, job, name, after, None, now).await?;
    Ok(stage)
}

/// The ID of the stage that `key` creates in `job`.
fn stage_id(job: Uuid, key: Uuid) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"pipeline-stage");
    hash.update(job.as_bytes());
    hash.update(key.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize()[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// A caller's retry key identifies a single stage in this job, even after the stage is edited.
pub async fn create_idempotent(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    name: &str,
    after: Option<PipelineStageId>,
    request_key: Option<Uuid>,
    now: Timestamp,
) -> Result<(Stage, bool), StageError> {
    let name = valid_name(name)?;
    // Scope the key to the job so a key from another job cannot address its rows.
    let id = request_key.map_or_else(Uuid::new_v4, |key| stage_id(job.as_uuid(), key));
    let status = pipeline::lock_job_for_stage_write(tx, unit, job)
        .await?
        .ok_or(StageError::NotFound)?;
    if request_key.is_some()
        && let Some(stage) = pipeline::get_stage(tx, unit, job, id).await?
    {
        return Ok((stage, false));
    }
    require_writable_status(status)?;
    let mut stages = ordered_active_stages(tx, unit, job).await?;
    if stages.len() >= MAX_ACTIVE_STAGES {
        return Err(StageError::Conflict(
            "The pipeline already has 20 active stages.",
        ));
    }
    let key = allocate_position(tx, unit, job, &mut stages, after, now).await?;
    let stage = pipeline::insert_stage(tx, unit, job, id, name, &key, now).await?;
    events::record(
        tx,
        unit,
        job,
        NewEvent::new(EventKind::StagesChanged).stages([stage.id]),
    )
    .await?;
    Ok((stage, true))
}

pub async fn update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    id: PipelineStageId,
    patch: StagePatch,
    now: Timestamp,
) -> Result<Stage, StageError> {
    lock_writable_job(tx, unit, job).await?;
    let mut stage = pipeline::get_stage(tx, unit, job, id.as_uuid())
        .await?
        .ok_or(StageError::NotFound)?;
    if stage.archived_at.is_some() {
        return Err(StageError::Conflict("An archived stage cannot be edited."));
    }
    if let Some(expected) = patch.expected_entry_automations
        && expected != stage.entry_automations_json.0
    {
        return Err(StageError::Conflict(
            "The stage automations changed since they were loaded.",
        ));
    }
    if let Some(name) = patch.name {
        stage.name = match name {
            Some(ref name) => Some(valid_name(name)?.to_owned()),
            None if stage.default_key.is_some() => None,
            None => return Err(StageError::Name),
        };
    }
    if let Some(after) = patch.after_stage_id {
        if stage.category != "active" {
            return Err(StageError::Conflict(
                "Hired and rejected stages cannot be reordered.",
            ));
        }
        let mut stages = ordered_active_stages(tx, unit, job).await?;
        stages.retain(|stage| stage.id != id.as_uuid());
        stage.position = allocate_position(tx, unit, job, &mut stages, after, now).await?;
    }
    if let Some(automations) = patch.entry_automations {
        stage.entry_automations_json = sqlx::types::Json(automations);
    }
    let stage = pipeline::update_stage(tx, unit, job, &stage, now).await?;
    events::record(
        tx,
        unit,
        job,
        NewEvent::new(EventKind::StagesChanged).stages([stage.id]),
    )
    .await?;
    Ok(stage)
}

pub async fn archive(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    id: PipelineStageId,
    now: Timestamp,
) -> Result<Stage, StageError> {
    lock_writable_job(tx, unit, job).await?;
    let stage = pipeline::lock_stage_for_update(tx, unit, job, id.as_uuid())
        .await?
        .ok_or(StageError::NotFound)?;
    if stage.category != "active" || stage.archived_at.is_some() {
        return Err(StageError::Conflict("Only active stages can be archived."));
    }
    if ordered_active_stages(tx, unit, job).await?.len() == 1 {
        return Err(StageError::Conflict(
            "The pipeline must have at least one active stage.",
        ));
    }
    if pipeline::stage_has_applications(tx, unit, job, id.as_uuid()).await? {
        return Err(StageError::Conflict("The stage still has applications."));
    }
    let stage = pipeline::archive_stage(tx, unit, job, id.as_uuid(), now).await?;
    events::record(
        tx,
        unit,
        job,
        NewEvent::new(EventKind::StagesChanged).stages([stage.id]),
    )
    .await?;
    Ok(stage)
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_idempotent_stage_id_is_fixed() {
        assert_eq!(
            stage_id(Uuid::from_u128(1), Uuid::from_u128(2)).to_string(),
            "abdf8f1a-93ea-85b0-bc4c-479582918a56"
        );
    }
}
