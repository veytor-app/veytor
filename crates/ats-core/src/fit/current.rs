//! The inputs of an application's explanation as they are now (resume matching spec §7.9). The
//! explanation job and every read of an explanation take the hash from here, so a stored
//! explanation is current for all of them or for none.

use std::collections::HashMap;

use sqlx::Row;
use uuid::Uuid;

use super::input_hash::{ExplanationInput, explanation_input_hash};
use crate::ai::EmbeddingSupport;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::jobs::Requirements;
use crate::repo::tenant_sql;
use crate::resumes::staff::application_documents;
use crate::tenancy::TenantTx;

/// The version of the `fit.explain` prompt. A new one makes every stored explanation stale.
pub const PROMPT_VERSION: &str = "fit.explain.1";

const JOBS: &str = "\
SELECT a.id AS application_id, j.title, j.description, j.requirements_json::text AS requirements
FROM applications a
JOIN jobs j
  ON j.organization_id = a.organization_id AND j.business_unit_id = a.business_unit_id
  AND j.id = a.job_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)";

/// The scoring parse of each document: its latest `succeeded` parse.
const SCORING_PARSES: &str = "\
SELECT DISTINCT ON (document_id) document_id, id, source_text_sha256
FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND document_id = ANY($3)
  AND status = 'succeeded'
ORDER BY document_id, created_at DESC, id DESC";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentInput {
    pub input_hash: [u8; 32],
    pub resume_parse_id: Uuid,
}

/// The current input of the explanation of `application`, or `None`: the unit has no such
/// application, it has no eligible resume document with a succeeded parse, or `support` has no
/// embedding configuration. It does not check
/// consent: [`super::current_explanation`] and the job do.
pub async fn current_explanation_input(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<CurrentInput>, DbError> {
    Ok(
        current_explanation_inputs(tx, keys, support, unit, &[application])
            .await?
            .remove(&application),
    )
}

/// [`current_explanation_input`] of each of `applications` that has one, in a fixed number of
/// queries.
pub(crate) async fn current_explanation_inputs(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<HashMap<Uuid, CurrentInput>, DbError> {
    let (EmbeddingSupport::Configured(configuration) | EmbeddingSupport::Unusable(configuration)) =
        support
    else {
        return Ok(HashMap::new());
    };
    let organization = tx.organization_id().as_uuid();
    let documents = application_documents(tx, keys, unit, applications).await?;
    let document_ids: Vec<Uuid> = documents.values().copied().collect();
    let mut parses = HashMap::new();
    for row in sqlx::query(&tenant_sql(SCORING_PARSES))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(&document_ids)
        .fetch_all(tx.conn())
        .await?
    {
        // A parse with no source text leaves the document with nothing to explain.
        if let Some(digest) = row.try_get::<Option<Vec<u8>>, _>("source_text_sha256")? {
            let digest = <[u8; 32]>::try_from(digest)
                .map_err(|_| DbError::Query("a digest is not 32 bytes".into()))?;
            parses.insert(
                row.try_get::<Uuid, _>("document_id")?,
                (row.try_get::<Uuid, _>("id")?, digest),
            );
        }
    }
    let embedding_configuration = configuration.digest(0);
    let mut inputs = HashMap::new();
    for job in sqlx::query(&tenant_sql(JOBS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?
    {
        let application: Uuid = job.try_get("application_id")?;
        let Some(&(resume_parse_id, source_text_sha256)) = documents
            .get(&application)
            .and_then(|document| parses.get(document))
        else {
            continue;
        };
        let requirements: Requirements = serde_json::from_str(job.try_get("requirements")?)
            .map_err(|_| DbError::Query("a stored job column does not parse".into()))?;
        let input_hash = explanation_input_hash(&ExplanationInput {
            prompt_version: PROMPT_VERSION,
            job_title: job.try_get("title")?,
            job_description: job.try_get("description")?,
            criteria: &requirements.criteria,
            calibration_version: None,
            resume_parse_id,
            source_text_sha256,
            embedding_configuration: &embedding_configuration,
        });
        inputs.insert(
            application,
            CurrentInput {
                input_hash,
                resume_parse_id,
            },
        );
    }
    Ok(inputs)
}
