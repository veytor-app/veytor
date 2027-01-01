//! The dormant assessment table has no public writer or export section yet.
//! Keep erasure scoped even for rows created by a test or a later deployment.

use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::tenant_sql;
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

pub(crate) struct Assessments;
pub(crate) static PROVIDER: Assessments = Assessments;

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
