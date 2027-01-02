use super::*;
use crate::interviews::recording::{self, Pending};
use crate::storage::ObjectKey;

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
}
