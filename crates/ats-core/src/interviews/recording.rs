//! A recording's two short transactions bracket the stream. Both use the
//! candidate, application and interview lock order of the transcript writer.

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::InterviewId;
use crate::repo::{
    self,
    object_deletions::{self, DeletionReason, Due, NewDeletion},
    tenant_sql,
};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

use super::transcripts::{self, Access, Error};

pub struct Pending {
    id: InterviewId,
    key: ObjectKey,
}

impl Pending {
    pub fn key(&self) -> &ObjectKey {
        &self.key
    }
}

pub struct Recording {
    pub media_type: &'static str,
    pub size_bytes: i64,
    pub sha256: [u8; 32],
}

async fn lock(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<bool, Error> {
    let row = transcripts::load(tx, access, id, true).await?.row;
    transcripts::guard_write(tx, access, row.application_id, clock).await?;
    // Recheck authorization after the application lock serializes panel changes.
    transcripts::load(tx, access, id, true).await?;
    let attached: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT recording_object_key IS NOT NULL FROM interviews
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND kind = 'human_with_ai_copilot' AND status IN ('awaiting_speakers', 'ready')
         FOR UPDATE",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(access.unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_optional(tx.conn())
    .await?
    .ok_or(Error::NotFound)?;
    Ok(attached)
}

pub async fn reserve(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<Pending, Error> {
    if lock(tx, access, id, clock).await? {
        return Err(Error::State);
    }
    let org = tx.organization_id().as_uuid();
    let key = ObjectKey::for_organization(
        org,
        "interviews",
        &format!("{id}/recordings/{}", Uuid::new_v4()),
    )
    .map_err(|error| DbError::Query(Box::new(error)))?;
    let now = clock();
    sqlx::query(
        "INSERT INTO interview_pending_uploads
        (organization_id, business_unit_id, interview_id, object_key, created_at)
        VALUES ($1, $2, $3, $4, to_timestamp($5::float8 / 1000000))",
    )
    .bind(org)
    .bind(access.unit.as_uuid())
    .bind(id.as_uuid())
    .bind(key.as_str())
    .bind(repo::micros(now))
    .execute(tx.conn())
    .await?;
    for hours in [24, 25] {
        let due = now
            .checked_add(SignedDuration::from_hours(hours))
            .map_err(|error| DbError::Query(Box::new(error)))?;
        object_deletions::schedule(
            tx,
            &NewDeletion {
                object_key: &key,
                erasure_request_id: None,
                reason: DeletionReason::UploadReconcile,
                due: Due::At(due),
            },
            now,
        )
        .await
        .map_err(|error| DbError::Query(Box::new(error)))?;
    }
    Ok(Pending { id, key })
}

pub async fn attach(
    tx: &mut TenantTx,
    access: Access,
    pending: &Pending,
    file: &Recording,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<(), Error> {
    if lock(tx, access, pending.id, clock).await? {
        return Err(Error::State);
    }
    let org = tx.organization_id().as_uuid();
    let key = pending.key.as_str();
    let now = repo::micros(clock());
    // Use the same key lock as the outbox worker, before touching either deadline.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
        'object_deletions:' || $1::uuid::text || ':' || $2::text, 0))",
    )
    .bind(org)
    .bind(key)
    .execute(tx.conn())
    .await?;
    let valid: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM interview_pending_uploads
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3
           AND object_key = $4 AND attempt_id IS NULL
           AND created_at + interval '24 hours' > to_timestamp($5::float8 / 1000000))
         AND (SELECT count(*) FROM object_deletions
          WHERE /*tenant*/organization_id = $1 AND object_key = $4 AND reason = 'upload_reconcile'
            AND attempts = 0) = 2",
    ))
    .bind(org)
    .bind(access.unit.as_uuid())
    .bind(pending.id.as_uuid())
    .bind(key)
    .bind(now)
    .fetch_one(tx.conn())
    .await?;
    if !valid {
        return Err(Error::State);
    }
    sqlx::query(&tenant_sql("UPDATE interviews SET recording_object_key = $4, recording_content_kind = $5,
        recording_size_bytes = $6, recording_sha256 = $7, recording_uploaded_at = to_timestamp($8::float8 / 1000000)
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3"))
        .bind(org).bind(access.unit.as_uuid()).bind(pending.id.as_uuid()).bind(key)
        .bind(file.media_type).bind(file.size_bytes).bind(&file.sha256[..]).bind(now).execute(tx.conn()).await?;
    sqlx::query(&tenant_sql(
        "DELETE FROM interview_pending_uploads
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND object_key = $3",
    ))
    .bind(org)
    .bind(access.unit.as_uuid())
    .bind(key)
    .execute(tx.conn())
    .await?;
    sqlx::query(&tenant_sql(
        "DELETE FROM object_deletions
        WHERE /*tenant*/organization_id = $1 AND object_key = $2 AND reason = 'upload_reconcile'",
    ))
    .bind(org)
    .bind(key)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn delete(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    now: Timestamp,
) -> Result<(), Error> {
    if !access.manage {
        return Err(Error::Forbidden);
    }
    let row = transcripts::load(tx, access, id, true).await?.row;
    let candidate = repo::applications::candidate_of(tx, access.unit, row.application_id)
        .await?
        .ok_or(Error::NotFound)?;
    repo::candidates::get_for_update(tx, access.unit, candidate)
        .await?
        .ok_or(Error::NotFound)?;
    repo::applications::lock_for_interview(tx, access.unit, row.application_id)
        .await?
        .ok_or(Error::NotFound)?;
    let org = tx.organization_id().as_uuid();
    let key: Option<String> = sqlx::query_scalar(&tenant_sql(
        "SELECT recording_object_key FROM interviews
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
          AND status <> 'purged' FOR UPDATE",
    ))
    .bind(org)
    .bind(access.unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_optional(tx.conn())
    .await?
    .ok_or(Error::NotFound)?;
    let key = ObjectKey::parse_stored(&key.ok_or(Error::NotFound)?)
        .map_err(|error| DbError::Query(Box::new(error)))?;
    sqlx::query(&tenant_sql(
        "UPDATE interviews SET recording_object_key = NULL, recording_content_kind = NULL,
        recording_size_bytes = NULL, recording_sha256 = NULL, recording_uploaded_at = NULL
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
    ))
    .bind(org)
    .bind(access.unit.as_uuid())
    .bind(id.as_uuid())
    .execute(tx.conn())
    .await?;
    object_deletions::schedule(
        tx,
        &NewDeletion {
            object_key: &key,
            erasure_request_id: None,
            reason: DeletionReason::Disposed,
            due: Due::AtOnce,
        },
        now,
    )
    .await
    .map_err(|error| DbError::Query(Box::new(error)))?;
    Ok(())
}
