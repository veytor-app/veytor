//! The importer's candidate data (migration importer spec §7.9): export and erasure.

use serde_json::{Map, Value, json};

use super::end::end;
use super::model::BatchStatus;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::imports as store;
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

pub(crate) struct Imports;

pub(crate) static PROVIDER: Imports = Imports;

impl CandidateDataProvider for Imports {
    fn tables(&self) -> &'static [&'static str] {
        &["import_rows", "import_batches"]
    }

    /// The retained values of the rows joined to the candidate. A tax ID's digest is not listed.
    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let rows =
                store::values_of(tx, candidate.business_unit_id, candidate.candidate_id).await?;
            let mut section = Map::new();
            if rows.is_empty() {
                return Ok(section);
            }
            let rows = rows
                .into_iter()
                .map(|(batch_id, line, mut values)| {
                    if let Some(tax_id) = values.get_mut("tax_id").and_then(Value::as_object_mut) {
                        tax_id.remove("digest");
                    }
                    json!({ "import_id": batch_id, "line": line, "values": values })
                })
                .collect();
            section.insert("import_rows".into(), Value::Array(rows));
            Ok(section)
        })
    }

    /// Ends every batch that holds content and names the candidate, a committing one included,
    /// and returns the files to delete.
    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            let unit = candidate.business_unit_id;
            let mut files = Vec::new();
            for id in store::lock_naming(tx, unit, candidate.candidate_id).await? {
                let batch = store::get(tx, unit, id)
                    .await?
                    .ok_or(PrivacyError::NotFound)?;
                let ended = end(tx, &batch, BatchStatus::Cancelled, None, candidate.at).await?;
                files.extend(ended.flatten());
            }
            Ok(files)
        })
    }
}
