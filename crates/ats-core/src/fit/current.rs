//! The inputs of an application's explanation as they are now (resume matching spec §7.9). The
//! explanation job and every read of an explanation take the hash from here, so a stored
//! explanation is current for all of them or for none.

use sha2::{Digest, Sha256};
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

const JOB: &str = "\
SELECT j.title, j.description, j.requirements_json::text AS requirements
FROM applications a
JOIN jobs j
  ON j.organization_id = a.organization_id AND j.business_unit_id = a.business_unit_id
  AND j.id = a.job_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3";

/// The scoring parse: the latest `succeeded` parse of the document.
const SCORING_PARSE: &str = "\
SELECT id, source_text FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND document_id = $3
  AND status = 'succeeded'
ORDER BY created_at DESC, id DESC
LIMIT 1";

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
    let EmbeddingSupport::Configured(configuration) = support else {
        return Ok(None);
    };
    let organization = tx.organization_id();
    let documents = application_documents(tx, keys, unit, &[application]).await?;
    let Some(&document) = documents.get(&application) else {
        return Ok(None);
    };
    let Some(job) = sqlx::query(&tenant_sql(JOB))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    let Some(parse) = sqlx::query(&tenant_sql(SCORING_PARSE))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(document)
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    let Some(source_text) = parse.try_get::<Option<String>, _>("source_text")? else {
        return Ok(None);
    };
    let requirements: Requirements = serde_json::from_str(job.try_get("requirements")?)
        .map_err(|_| DbError::Query("a stored job column does not parse".into()))?;
    let resume_parse_id: Uuid = parse.try_get("id")?;
    let input_hash = explanation_input_hash(&ExplanationInput {
        prompt_version: PROMPT_VERSION,
        job_title: job.try_get("title")?,
        job_description: job.try_get("description")?,
        criteria: &requirements.criteria,
        calibration_version: None,
        resume_parse_id,
        source_text_sha256: Sha256::digest(source_text.as_bytes()).into(),
        embedding_configuration: &configuration.digest(0),
    });
    Ok(Some(CurrentInput {
        input_hash,
        resume_parse_id,
    }))
}
