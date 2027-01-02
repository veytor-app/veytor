//! A recording's two short transactions bracket the stream. Both use the
//! candidate, application and interview lock order of the transcript writer.

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{CandidateId, ConsentId, InterviewId};
use crate::privacy::audit::AuditEvent;
use crate::privacy::guard::{ConsentError, active_grants};
use crate::repo::{
    self,
    object_deletions::{self, DeletionReason, Due, NewDeletion},
    tenant_sql,
};
use crate::storage::{ObjectKey, StoredObject};
use crate::tenancy::TenantTx;

use super::transcripts::{self, Access, Error};

pub struct Pending {
    pub(super) attempt: Option<crate::ids::InterviewAttemptId>,
    id: InterviewId,
    pub(super) grant: ConsentId,
    key: ObjectKey,
    first_cleanup: Timestamp,
}

impl Pending {
    pub fn first_cleanup(&self) -> Timestamp {
        self.first_cleanup
    }

    pub fn key(&self) -> &ObjectKey {
        &self.key
    }
}

pub struct Recording {
    pub media_type: &'static str,
    pub size_bytes: i64,
    pub sha256: [u8; 32],
}

impl Recording {
    pub fn from_stored(file: &StoredObject, media_type: &'static str) -> Result<Self, Error> {
        let mut sha256 = [0; 32];
        hex::decode_to_slice(&file.sha256, &mut sha256)
            .map_err(|error| DbError::Query(Box::new(error)))?;
        let size_bytes =
            i64::try_from(file.size_bytes).map_err(|error| DbError::Query(Box::new(error)))?;
        Ok(Self {
            media_type,
            size_bytes,
            sha256,
        })
    }
}

async fn lock(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<(CandidateId, ConsentId, bool), Error> {
    let row = transcripts::load(tx, access, id, true).await?.row;
    let (candidate, _, grant) =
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
    Ok((candidate, grant, attached))
}

pub async fn reserve(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<Pending, Error> {
    let (_, grant, attached) = lock(tx, access, id, clock).await?;
    if attached {
        return Err(Error::State);
    }
    let org = tx.organization_id().as_uuid();
    let key = ObjectKey::for_organization(
        org,
        "interviews",
        &format!("{id}/recordings/{}", Uuid::new_v4()),
    )
    .map_err(|error| DbError::Query(Box::new(error)))?;
    reserve_upload(tx, access.unit, id, None, grant, key, clock()).await
}

pub(super) async fn reserve_upload(
    tx: &mut TenantTx,
    unit: crate::ids::BusinessUnitId,
    id: InterviewId,
    attempt: Option<crate::ids::InterviewAttemptId>,
    grant: ConsentId,
    key: ObjectKey,
    now: Timestamp,
) -> Result<Pending, Error> {
    let org = tx.organization_id().as_uuid();
    sqlx::query(
        "INSERT INTO interview_pending_uploads
        (organization_id, business_unit_id, interview_id, object_key, created_at, attempt_id)
        VALUES ($1, $2, $3, $4, to_timestamp($5::float8 / 1000000), $6)",
    )
    .bind(org)
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .bind(key.as_str())
    .bind(repo::micros(now))
    .bind(attempt.map(|id| id.as_uuid()))
    .execute(tx.conn())
    .await?;
    let deadline = |hours| {
        now.checked_add(SignedDuration::from_hours(hours))
            .map_err(|error| DbError::Query(Box::new(error)))
    };
    let first_cleanup = deadline(24)?;
    for due in [first_cleanup, deadline(25)?] {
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
    Ok(Pending {
        attempt,
        id,
        grant,
        key,
        first_cleanup,
    })
}

/// A store that completes after the reconciliation sweeps needs a fresh intent.
/// The key is unique to this reservation and has never been attached.
pub async fn reconcile_late_upload(
    tx: &mut TenantTx,
    pending: &Pending,
    now: Timestamp,
) -> Result<(), Error> {
    object_deletions::schedule(
        tx,
        &NewDeletion {
            object_key: pending.key(),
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

pub async fn attach(
    tx: &mut TenantTx,
    access: Access,
    pending: &Pending,
    file: &Recording,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<(), Error> {
    let (candidate, grant, attached) = match lock(tx, access, pending.id, clock).await {
        Err(Error::NotFound) => {
            return Err(ConsentError::NoActiveConsent {
                purpose: Purpose::InterviewRecording,
            }
            .into());
        }
        result => result?,
    };
    if grant != pending.grant {
        return Err(ConsentError::NoActiveConsent {
            purpose: Purpose::InterviewRecording,
        }
        .into());
    }
    if attached {
        return Err(Error::State);
    }
    let org = tx.organization_id().as_uuid();
    let key = pending.key.as_str();
    let at = clock();
    let now = repo::micros(at);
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
    transcripts::audit(
        tx,
        access,
        candidate,
        AuditEvent::InterviewRecordingAdded {
            interview_id: pending.id,
        },
        at,
    )
    .await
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
    transcripts::audit(
        tx,
        access,
        candidate,
        AuditEvent::InterviewRecordingDeleted { interview_id: id },
        now,
    )
    .await
}

/// A checked recording, with its storage key kept out of all response types.
pub struct Playback {
    pub key: ObjectKey,
    pub media_type: String,
    pub size: u64,
}

pub(super) fn playback(
    org: uuid::Uuid,
    key: String,
    media_type: String,
    size: i64,
) -> Result<Playback, Error> {
    let key = ObjectKey::parse_stored(&key).map_err(|_| Error::NotFound)?;
    if !key.belongs_to(org) || size <= 0 {
        return Err(Error::NotFound);
    }
    Ok(Playback {
        key,
        media_type,
        size: size as u64,
    })
}

pub async fn for_staff(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<Playback, Error> {
    let row = transcripts::load(tx, access, id, false).await?.row;
    let candidate = repo::applications::candidate_of(tx, access.unit, row.application_id)
        .await?
        .ok_or(Error::NotFound)?;
    require_playback_consent(tx, access.unit, candidate, clock()).await?;
    let org = tx.organization_id().as_uuid();
    let (key, media, size) = sqlx::query_as(&tenant_sql(
        "SELECT recording_object_key, recording_content_kind, recording_size_bytes FROM interviews
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND candidate_id = $4 AND status <> 'purged' AND recording_object_key IS NOT NULL",
    ))
    .bind(org)
    .bind(access.unit.as_uuid())
    .bind(id.as_uuid())
    .bind(candidate.as_uuid())
    .fetch_optional(tx.conn())
    .await?
    .ok_or(Error::NotFound)?;
    playback(org, key, media, size)
}

pub(super) async fn require_playback_consent(
    tx: &mut TenantTx,
    unit: crate::ids::BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), Error> {
    let row = repo::candidates::get(tx, unit, candidate)
        .await?
        .ok_or(Error::NotFound)?;
    let grants = active_grants(tx, unit, &[candidate], &[Purpose::InterviewRecording], now).await?;
    if row.is_anonymized() || grants[&candidate][0].is_none() {
        return Err(Error::NotFound);
    }
    Ok(())
}
