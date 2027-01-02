//! `outreach_template_checks` (outreach spec §5.9) and the task that refreshes them (§7.6).

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::{Row, types::Json};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::ChannelAccountId;
use crate::messaging::templates::TemplateText;
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The task that checks an account's templates again after a write of that account.
pub const QUEUE: &str = "outreach.template_check";

/// IDs only: the task reads the account and the sequences when it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    pub organization_id: Uuid,
    pub account_id: Uuid,
}

/// Enqueues the check in the transaction of the account write.
pub(crate) async fn enqueue(tx: &mut TenantTx, account: ChannelAccountId) -> Result<(), DbError> {
    let input = Input {
        organization_id: tx.organization_id().as_uuid(),
        account_id: account.as_uuid(),
    };
    crate::talent::queue::enqueue(tx.conn(), QUEUE, &input, std::time::Duration::ZERO).await
}

/// One result of a check.
#[derive(Debug, Clone)]
pub struct Check {
    pub template_name: String,
    pub language: String,
    pub template_sha256: [u8; 32],
    pub passed: bool,
    pub body_parameters: Option<u16>,
    pub fixed_text: Option<TemplateText>,
}

/// Writes a result for the account as it was at `revision`. The same result again changes
/// nothing, so `checked_at` is when the result last changed.
pub async fn record(
    tx: &mut TenantTx,
    account: ChannelAccountId,
    revision: Timestamp,
    check: &Check,
    now: Timestamp,
) -> Result<(), DbError> {
    let parameters = check
        .body_parameters
        .map(|count| i16::try_from(count).unwrap_or(i16::MAX));
    sqlx::query(&tenant_sql(
        "INSERT INTO outreach_template_checks AS c (organization_id, account_id, template_name,
             language, account_revision, template_sha256, passed, body_parameters, fixed_text,
             checked_at)
         VALUES ($1, $2, $3, $4, to_timestamp($5::float8 / 1000000), $6, $7, $8, $9,
             to_timestamp($10::float8 / 1000000))
         ON CONFLICT (organization_id, account_id, template_name, language) DO UPDATE SET
             account_revision = excluded.account_revision,
             template_sha256 = excluded.template_sha256, passed = excluded.passed,
             body_parameters = excluded.body_parameters, fixed_text = excluded.fixed_text,
             checked_at = excluded.checked_at
         WHERE /*tenant*/c.organization_id = $1
             AND (c.account_revision, c.template_sha256, c.passed)
                 IS DISTINCT FROM
                 (excluded.account_revision, excluded.template_sha256, excluded.passed)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(account.as_uuid())
    .bind(&check.template_name)
    .bind(&check.language)
    .bind(micros(revision))
    .bind(check.template_sha256.as_slice())
    .bind(check.passed)
    .bind(parameters)
    .bind(check.fixed_text.as_ref().map(Json))
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// What a passing check read, for the claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passing {
    /// The parameters of the template's body; a step with another number must not be sent.
    pub body_parameters: u16,
    /// For the legal guardrail on the text the recipient reads.
    pub fixed_text: TemplateText,
}

/// The passing result of this template for this account at this revision (its `updated_at`).
/// `None` means the template is unchecked. Read it under the channel lock.
pub async fn passing(
    tx: &mut TenantTx,
    account: ChannelAccountId,
    revision: Timestamp,
    template_name: &str,
    language: &str,
) -> Result<Option<Passing>, DbError> {
    let row = sqlx::query(&tenant_sql(
        "SELECT body_parameters, fixed_text FROM outreach_template_checks
         WHERE /*tenant*/organization_id = $1 AND account_id = $2 AND template_name = $3
             AND language = $4 AND account_revision = to_timestamp($5::float8 / 1000000)
             AND passed",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(account.as_uuid())
    .bind(template_name)
    .bind(language)
    .bind(micros(revision))
    .fetch_optional(tx.conn())
    .await?;
    let Some(row) = row else { return Ok(None) };
    let count: Option<i16> = row.try_get("body_parameters")?;
    let text: Option<Json<TemplateText>> = row.try_get("fixed_text")?;
    Ok(count
        .and_then(|count| u16::try_from(count).ok())
        .zip(text)
        .map(|(body_parameters, Json(fixed_text))| Passing {
            body_parameters,
            fixed_text,
        }))
}

/// A template a WhatsApp step names, with the parameters that step maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub template_name: String,
    pub language: String,
    pub parameters: usize,
}

/// Every template the organization's work still needs: those of the WhatsApp steps of its
/// `active` sequences. The steps that only an active enrollment's snapshot holds join here.
pub async fn references(tx: &mut TenantTx) -> Result<Vec<Reference>, DbError> {
    let rows = sqlx::query(&tenant_sql(
        "SELECT DISTINCT step->'whatsapp_template'->>'name' AS name,
             step->'whatsapp_template'->>'language' AS language,
             jsonb_array_length(step->'whatsapp_template'->'parameters') AS parameters
         FROM outreach_sequences s CROSS JOIN LATERAL jsonb_array_elements(s.steps) step
         WHERE /*tenant*/s.organization_id = $1 AND s.status = 'active'
             AND step->>'channel' = 'whatsapp'
         ORDER BY 1, 2, 3",
    ))
    .bind(tx.organization_id().as_uuid())
    .fetch_all(tx.conn())
    .await?;
    rows.into_iter()
        .map(|row| {
            let parameters: i32 = row.try_get("parameters")?;
            Ok(Reference {
                template_name: row.try_get("name")?,
                language: row.try_get("language")?,
                parameters: usize::try_from(parameters).unwrap_or_default(),
            })
        })
        .collect()
}
