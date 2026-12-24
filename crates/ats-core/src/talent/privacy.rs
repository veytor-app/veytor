//! The candidate data registry's claim on the talent profile tables. Nothing writes them yet, and
//! their export, erasure and purge come with the slice that does. Until then this provider fails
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

pub(crate) const PROVIDER: TalentPool = TalentPool;

pub(crate) struct TalentPool;

/// An embedding cannot exist without its profile, so the profile answers for both.
async fn refuse_rows(tx: &mut TenantTx, candidate: &CandidateRef) -> Result<(), PrivacyError> {
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM talent_profiles
                        WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)",
    )
    .bind(tx.organization_id().as_uuid())
    .bind(candidate.business_unit_id.as_uuid())
    .bind(candidate.candidate_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(DbError::from)?;
    if held {
        return Err(DbError::Query("talent profiles have no export or erasure yet".into()).into());
    }
    Ok(())
}

impl CandidateDataProvider for TalentPool {
    fn tables(&self) -> &'static [&'static str] {
        &["talent_profiles", "talent_profile_embeddings"]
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
