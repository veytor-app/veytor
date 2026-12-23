//! The candidate data registry's claim on the parsing and matching tables. Erasure deletes the
//! parses, embeddings and evaluations. Export, and the erasure of inbound email receipts, come with
//! the slices that write and read them. Until then they fail closed: a candidate with such a row
//! gets an error, never an export or erasure that silently skips it.

use futures_util::future::BoxFuture;
use serde_json::Map;

use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::tenant_sql;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

pub(crate) const PROVIDER: ResumeMatching = ResumeMatching;

pub(crate) struct ResumeMatching;

/// In order: the applications stop referring to a document, which the providers after this one
/// delete and no foreign key action releases; then the rows that refer to a parse, then the parses.
const ERASE: [&str; 4] = [
    "UPDATE applications SET resume_document_id = NULL
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
       AND resume_document_id IS NOT NULL",
    "DELETE FROM application_fit_evaluations
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM candidate_skill_embeddings
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM resume_parses
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
];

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
            refuse_receipts(tx, candidate).await?;
            for statement in ERASE {
                sqlx::query(&tenant_sql(statement))
                    .bind(tx.organization_id().as_uuid())
                    .bind(candidate.business_unit_id.as_uuid())
                    .bind(candidate.candidate_id.as_uuid())
                    .execute(tx.conn())
                    .await
                    .map_err(DbError::from)?;
            }
            Ok(Vec::new())
        })
    }
}

async fn refuse_receipts(tx: &mut TenantTx, candidate: &CandidateRef) -> Result<(), PrivacyError> {
    let held: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM inbound_email_receipts
                        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                          AND candidate_id = $3)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(candidate.business_unit_id.as_uuid())
    .bind(candidate.candidate_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(DbError::from)?;
    if held {
        return Err(DbError::Query("inbound email receipts have no erasure yet".into()).into());
    }
    Ok(())
}
