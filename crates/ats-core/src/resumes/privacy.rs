//! The candidate data registry's claim on the parsing and matching tables. Nothing writes them
//! yet, and their export and erasure come with the slices that do. Until then this provider fails
//! closed: a candidate with a row here gets an error, never an export or erasure that silently
//! skips it.

use futures_util::future::BoxFuture;
use serde_json::Map;

use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

pub(crate) const PROVIDER: ResumeMatching = ResumeMatching;

pub(crate) struct ResumeMatching;

async fn refuse_rows(tx: &mut TenantTx, candidate: &CandidateRef) -> Result<(), PrivacyError> {
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM resume_parses
                        WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)
             OR EXISTS (SELECT 1 FROM candidate_skill_embeddings
                        WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)
             OR EXISTS (SELECT 1 FROM application_fit_evaluations
                        WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)
             OR EXISTS (SELECT 1 FROM inbound_email_receipts
                        WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)",
    )
    .bind(tx.organization_id().as_uuid())
    .bind(candidate.business_unit_id.as_uuid())
    .bind(candidate.candidate_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(DbError::from)?;
    if held {
        return Err(DbError::Query(
            "resume parsing and matching records have no export or erasure yet".into(),
        )
        .into());
    }
    Ok(())
}

impl CandidateDataProvider for ResumeMatching {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "resume_parses",
            "candidate_skill_embeddings",
            "application_fit_evaluations",
            "inbound_email_receipts",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            refuse_rows(tx, candidate).await?;
            Ok(Map::new())
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            refuse_rows(tx, candidate).await?;
            Ok(Vec::new())
        })
    }
}
