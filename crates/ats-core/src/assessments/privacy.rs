//! The dormant assessment table has no public writer or export section yet.
//! Keep erasure scoped even for rows created by a test or a later deployment.

use crate::db::DbError;
use crate::ids::{AssessmentSubmissionId, BusinessUnitId, CandidateId};
use crate::privacy::ExportAudience;
use crate::privacy::audit::{Actor, AssessmentAction, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::tenant_sql;
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

pub(crate) struct Assessments;
pub(crate) static PROVIDER: Assessments = Assessments;

/// The caller holds the candidate lock. Invalidate every still-usable email link,
/// even if a later edit restores the old address. Shared links have no digest.
pub(crate) async fn email_corrected(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    let now = crate::repo::messaging_sessions::database_now(tx).await?;
    const CORRECT: &str = "WITH locked AS (
        SELECT id, status FROM assessment_submissions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND recipient_email_sha256 IS NOT NULL
          AND (status IN ('invited','started') OR (status IN ('submitted','timed_out')
            AND $4::text::timestamptz < greatest(expires_at, finalized_at + interval '1 hour')))
        ORDER BY id FOR UPDATE
    )
    UPDATE assessment_submissions s SET
        link_version = s.link_version + 1,
        status = CASE WHEN locked.status = 'started' THEN 'cancelled' ELSE s.status END,
        cancel_reason = CASE WHEN locked.status = 'started' THEN 'recipient_changed' ELSE s.cancel_reason END,
        finalized_at = CASE WHEN locked.status = 'started' THEN $4::text::timestamptz ELSE s.finalized_at END,
        answers = CASE WHEN locked.status = 'started' THEN '{}'::jsonb ELSE s.answers END,
        answers_saved_at = CASE WHEN locked.status = 'started' THEN NULL ELSE s.answers_saved_at END,
        invitation_email = CASE WHEN s.invitation_email IN ('pending','sending')
            OR (locked.status = 'invited' AND s.invitation_email = 'sent') THEN 'recipient_changed'
            ELSE s.invitation_email END,
        claim_token = NULL, claimed_until = NULL, frozen_delivery = NULL,
        updated_at = $4::text::timestamptz
    FROM locked WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
        AND s.candidate_id = $3 AND s.id = locked.id
    RETURNING s.id, locked.status";
    let changed: Vec<(uuid::Uuid, String)> = sqlx::query_as(&tenant_sql(CORRECT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(now.to_string())
        .fetch_all(tx.conn())
        .await?;
    for (id, status) in changed {
        if status == "started" {
            crate::repo::audit_logs::append(
                tx,
                &NewAuditEntry {
                    business_unit_id: Some(unit),
                    actor: Actor::System,
                    subject: Subject::Candidate(candidate),
                    event: AuditEvent::Assessment {
                        action: AssessmentAction::RecipientChanged,
                        submission: AssessmentSubmissionId::from_uuid(id),
                    },
                    trace_id: None,
                    occurred_at: now,
                },
            )
            .await?;
        }
    }
    Ok(())
}

impl CandidateDataProvider for Assessments {
    fn tables(&self) -> &'static [&'static str] {
        &["assessment_submissions"]
    }

    fn export<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async { Ok(ExportSection::new()) })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            const ERASE: &str = "UPDATE assessment_submissions
                SET status = CASE WHEN status IN ('invited','started') THEN 'cancelled' ELSE status END,
                    cancel_reason = CASE WHEN status IN ('invited','started') THEN 'candidate_erased' ELSE cancel_reason END,
                    finalized_at = coalesce(finalized_at, clock_timestamp()),
                    results_erased_at = clock_timestamp(), updated_at = clock_timestamp(),
                    recipient_email_sha256 = NULL, answers = '{}'::jsonb, answers_saved_at = NULL,
                    earned_points = NULL, total_points = NULL, knockout_flagged = NULL, passed = NULL,
                    disc_d = NULL, disc_i = NULL, disc_s = NULL, disc_c = NULL,
                    progression = CASE WHEN progression IS NOT NULL THEN 'erased' END,
                    invitation_email = CASE WHEN invitation_email IN ('pending','sending') THEN 'failed' ELSE invitation_email END,
                    claimed_until = NULL, claim_token = NULL, frozen_delivery = NULL
                WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
                    AND results_erased_at IS NULL";
            sqlx::query(&tenant_sql(ERASE))
                .bind(tx.organization_id().as_uuid())
                .bind(candidate.business_unit_id.as_uuid())
                .bind(candidate.candidate_id.as_uuid())
                .execute(tx.conn())
                .await
                .map_err(DbError::from)?;
            Ok(Vec::new())
        })
    }
}
