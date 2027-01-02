use super::*;
use crate::interviews::recording::{self, Pending, Recording};
use crate::storage::ObjectKey;
use crate::tenancy::{TenantScope, TenantTx};

impl LockedRoom {
    /// Only an ended, unsuperseded official attempt can accept an upload.
    async fn recording_slot(&mut self, id: InterviewAttemptId) -> Result<bool, Error> {
        self.require_consent()?;
        let attached: Option<bool> = sqlx::query_scalar(&tenant_sql(
            "SELECT recording_object_key IS NOT NULL FROM interview_attempts
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND interview_id=$3
              AND id=$4 AND mode='official' AND ended_at IS NOT NULL
              AND ended_at + interval '15 minutes' >= $5::text::timestamptz
              AND plan IS NOT NULL",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(self.link.interview.as_uuid())
        .bind(id.as_uuid())
        .bind(self.now.to_string())
        .fetch_optional(self.tx.conn())
        .await?;
        attached.ok_or(Error::StateConflict)
    }

    /// Reserve before streaming. A retry of an attached upload needs no new object.
    pub async fn reserve_attempt_recording(
        mut self,
        id: InterviewAttemptId,
    ) -> Result<Option<Pending>, Error> {
        if self.recording_slot(id).await? {
            return Ok(None);
        }
        let grant = self.require_consent()?.consent_id();
        let key = ObjectKey::for_organization(
            self.link.org.as_uuid(),
            "interviews",
            &format!(
                "{}/attempts/{id}/recordings/{}",
                self.link.interview,
                Uuid::new_v4()
            ),
        )
        .map_err(|_| Error::Unavailable)?;
        let pending = recording::reserve_upload(
            &mut self.tx,
            self.link.unit,
            self.link.interview,
            Some(id),
            grant,
            key,
            self.now,
        )
        .await
        .map_err(|_| Error::Unavailable)?;
        self.commit().await?;
        Ok(Some(pending))
    }

    /// Call under a fresh token lock, in the same transaction as the attachment.
    pub async fn recheck_recording(&mut self, pending: &Pending) -> Result<(), Error> {
        let id = pending.attempt.ok_or(Error::StateConflict)?;
        if self.recording_slot(id).await? || self.require_consent()?.consent_id() != pending.grant {
            return Err(Error::StateConflict);
        }
        let valid: bool = sqlx::query_scalar(&tenant_sql(
            "SELECT EXISTS(SELECT 1 FROM interview_pending_uploads
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2
              AND interview_id=$3 AND attempt_id=$4 AND object_key=$5)
             AND (SELECT count(*) FROM object_deletions
              WHERE /*tenant*/organization_id=$1 AND object_key=$5
              AND reason='upload_reconcile' AND attempts=0)=2",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(self.link.interview.as_uuid())
        .bind(id.as_uuid())
        .bind(pending.key().as_str())
        .fetch_one(self.tx.conn())
        .await?;
        if !valid {
            return Err(Error::StateConflict);
        }
        Ok(())
    }

    /// Attaches a stored upload under a fresh room lock, and commits. A retry that lost the
    /// race attaches nothing and queues its own object for deletion.
    pub async fn attach_attempt_recording(
        mut self,
        pending: &Pending,
        file: &Recording,
    ) -> Result<(), Error> {
        let id = pending.attempt.ok_or(Error::StateConflict)?;
        if self.recording_slot(id).await? {
            recording::reconcile_late_upload(&mut self.tx, pending, self.now)
                .await
                .map_err(|_| Error::Unavailable)?;
            return self.commit().await;
        }
        let org = self.link.org.as_uuid();
        let key = pending.key().as_str();
        lock_key(&mut self.tx, org, key).await?;
        self.recheck_recording(pending).await?;
        sqlx::query(&tenant_sql(
            "UPDATE interview_attempts SET recording_object_key=$4, recording_size_bytes=$5,
             recording_sha256=$6
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3",
        ))
        .bind(org)
        .bind(self.link.unit.as_uuid())
        .bind(id.as_uuid())
        .bind(key)
        .bind(file.size_bytes)
        .bind(&file.sha256[..])
        .execute(self.tx.conn())
        .await?;
        sqlx::query(&tenant_sql(
            "DELETE FROM interview_pending_uploads
             WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND object_key=$3",
        ))
        .bind(org)
        .bind(self.link.unit.as_uuid())
        .bind(key)
        .execute(self.tx.conn())
        .await?;
        sqlx::query(&tenant_sql(
            "DELETE FROM object_deletions
             WHERE /*tenant*/organization_id=$1 AND object_key=$2 AND reason='upload_reconcile'",
        ))
        .bind(org)
        .bind(key)
        .execute(self.tx.conn())
        .await?;
        self.attach_chosen_recording().await?;
        self.commit().await
    }

    /// After the final state, the interview plays the chosen attempt's recording: the only
    /// official attempt that still has its plan. Attaching twice changes nothing.
    pub(super) async fn attach_chosen_recording(&mut self) -> Result<(), Error> {
        sqlx::query(&tenant_sql(
            "UPDATE interviews i SET recording_object_key=a.recording_object_key,
             recording_content_kind='audio/webm', recording_size_bytes=a.recording_size_bytes,
             recording_sha256=a.recording_sha256, recording_uploaded_at=$4::text::timestamptz
             FROM interview_attempts a
             WHERE /*tenant*/i.organization_id=$1 AND i.business_unit_id=$2 AND i.id=$3
              AND i.status IN ('completed','incomplete') AND i.transcript_segments_json IS NOT NULL
              AND i.recording_object_key IS NULL
              AND a.organization_id=i.organization_id AND a.business_unit_id=i.business_unit_id
              AND a.interview_id=i.id AND a.mode='official' AND a.plan IS NOT NULL
              AND a.recording_sha256 IS NOT NULL AND a.recording_object_key IS NOT NULL",
        ))
        .bind(self.link.org.as_uuid())
        .bind(self.link.unit.as_uuid())
        .bind(self.link.interview.as_uuid())
        .bind(self.now.to_string())
        .execute(self.tx.conn())
        .await?;
        Ok(())
    }
}

/// The key lock of the deletion worker, taken before either cleanup intent is read.
async fn lock_key(tx: &mut TenantTx, org: Uuid, key: &str) -> Result<(), Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
        'object_deletions:' || $1::uuid::text || ':' || $2::text, 0))",
    )
    .bind(org)
    .bind(key)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// An upload that the room could not attach after it was stored. It needs no room lock, so it
/// also works when the link no longer opens the room. The failure may be a lost answer to a
/// `COMMIT` that succeeded, so a key that a row holds is left alone.
pub async fn discard_upload(pool: &PgPool, link: RoomLink, pending: &Pending) -> Result<(), Error> {
    let mut tx = TenantTx::begin(pool, &TenantScope::new(link.org)).await?;
    let org = link.org.as_uuid();
    let key = pending.key().as_str();
    // Waits for a `COMMIT` that is still under way.
    lock_key(&mut tx, org, key).await?;
    let held: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM interview_attempts
           WHERE /*tenant*/organization_id=$1 AND recording_object_key=$2)
         OR EXISTS (SELECT 1 FROM interviews
           WHERE /*tenant*/organization_id=$1 AND recording_object_key=$2)",
    ))
    .bind(org)
    .bind(key)
    .fetch_one(tx.conn())
    .await?;
    if !held {
        let now = database_now(&mut tx).await?;
        recording::reconcile_late_upload(&mut tx, pending, now)
            .await
            .map_err(|_| Error::Unavailable)?;
    }
    Ok(tx.commit().await?)
}
