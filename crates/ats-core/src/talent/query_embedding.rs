//! The embedding of a search's semantic text (spec §§5.4 and 7.2; ADR 0012 section 2). It is
//! cached per unit, configuration and text digest; the cache holds no query text. A query that
//! cannot be embedded is not an error: the search runs without the semantic branch. No
//! transaction is open while the provider answers.

use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest as _, Sha256};
use sqlx::{PgPool, Row};

use super::jobs::TalentAi;
use crate::ai::{AiCallContext, EmbedRequest, Label, LlmError, ProviderKind, UntrustedInput};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::repo::tenant_sql;
use crate::tenancy::{TenantScope, TenantTx};

const PURPOSE: &str = "talent.query_embed";

/// What embeds the text of a search.
#[derive(Clone)]
pub struct QueryEmbeddings {
    pub pool: PgPool,
    /// `None` without an LLM gateway.
    pub ai: Option<TalentAi>,
    pub lock_timeout: Duration,
}

/// The text of one search. It holds recruiter text, so it has no `Debug`.
pub struct QueryRequest<'a> {
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    /// The reduced text of the screened query.
    pub text: &'a str,
    pub request_id: String,
    pub now: Timestamp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryEmbedding {
    pub values: Vec<f32>,
    pub config_digest: String,
    pub provider: ProviderKind,
    pub model: String,
    pub dimensions: usize,
    /// The provider's input tokens; `None` when the cache answered.
    pub input_tokens: Option<u64>,
}

impl QueryEmbeddings {
    pub async fn embed(
        &self,
        request: QueryRequest<'_>,
    ) -> Result<Option<QueryEmbedding>, DbError> {
        let Some(ai) = &self.ai else {
            return Ok(None);
        };
        let digest: [u8; 32] = Sha256::digest(request.text.as_bytes()).into();
        let organization = request.organization_id.as_uuid();
        let unit = request.business_unit_id.as_uuid();

        let mut tx = self.begin(request.organization_id).await?;
        let configuration = match ai.credentials.embedding_configuration(&mut tx).await {
            Ok(Some(configuration)) => configuration,
            // A failed read leaves the transaction unusable: the search cannot go on.
            Err(LlmError::Storage(error)) => return Err(error),
            Ok(None) | Err(_) => return Ok(None),
        };
        // The digest covers the dimensions, which only a stored row knows.
        let rows = sqlx::query(&tenant_sql(
            "SELECT config_digest, dimensions, model, embedding::text AS embedding
             FROM talent_query_embeddings
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND text_digest = $3",
        ))
        .bind(organization)
        .bind(unit)
        .bind(&digest[..])
        .fetch_all(tx.conn())
        .await?;
        for row in rows {
            let config_digest: String = row.try_get("config_digest")?;
            let dimensions = usize::try_from(row.try_get::<i32, _>("dimensions")?)
                .map_err(|_| DbError::Query("dimensions are out of range".into()))?;
            if configuration.digest(dimensions) != config_digest {
                continue;
            }
            let values = serde_json::from_str(row.try_get::<&str, _>("embedding")?)
                .map_err(|_| DbError::Query("a stored vector does not parse".into()))?;
            sqlx::query(&tenant_sql(
                "UPDATE talent_query_embeddings SET last_used_at = $5::timestamptz
                 WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                   AND config_digest = $3 AND text_digest = $4
                   AND last_used_at < $5::timestamptz - interval '1 day'",
            ))
            .bind(organization)
            .bind(unit)
            .bind(&config_digest)
            .bind(&digest[..])
            .bind(request.now.to_string())
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
            return Ok(Some(QueryEmbedding {
                values,
                config_digest,
                provider: configuration.provider,
                model: row.try_get("model")?,
                dimensions,
                input_tokens: None,
            }));
        }
        tx.commit().await?;

        let ctx = AiCallContext {
            organization_id: organization,
            purpose: PURPOSE,
            request_id: request.request_id,
        };
        let input = UntrustedInput::new(
            Label::new("query").expect("a label of the pattern"),
            request.text,
        );
        let answer = ai
            .gateway
            .embed(
                &ctx,
                EmbedRequest {
                    inputs: vec![input],
                },
            )
            .await;
        let Ok(mut answer) = answer else {
            return Ok(None);
        };
        let Some(values) = answer.vectors.pop() else {
            return Ok(None);
        };

        let vector = serde_json::to_string(&values)
            .map_err(|_| DbError::Query("a vector does not serialize".into()))?;
        let mut tx = self.begin(request.organization_id).await?;
        sqlx::query(
            "INSERT INTO talent_query_embeddings (organization_id, business_unit_id,
                 config_digest, text_digest, model, dimensions, embedding, created_at,
                 last_used_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7::vector, $8::timestamptz, $8::timestamptz)
             ON CONFLICT (organization_id, business_unit_id, config_digest, text_digest)
                 DO UPDATE SET last_used_at = EXCLUDED.last_used_at",
        )
        .bind(organization)
        .bind(unit)
        .bind(&answer.config_digest)
        .bind(&digest[..])
        .bind(&answer.model)
        .bind(i32::try_from(answer.dimensions).unwrap_or(i32::MAX))
        .bind(vector)
        .bind(request.now.to_string())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;

        Ok(Some(QueryEmbedding {
            values,
            config_digest: answer.config_digest,
            provider: answer.provider,
            model: answer.model,
            dimensions: answer.dimensions,
            input_tokens: Some(answer.usage.input),
        }))
    }

    async fn begin(&self, organization: OrganizationId) -> Result<TenantTx, DbError> {
        TenantTx::begin_guarded(
            &self.pool,
            &TenantScope::new(organization),
            self.lock_timeout,
        )
        .await
    }
}
