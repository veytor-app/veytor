//! The candidate data registry's claim on the talent index (talent pool search spec §7.7; ADR
//! 0012 section 5): the profile, its embedding, the claim of a refresh in flight, and the job
//! preferences in the export. Anonymization of the candidate nulls the preferences themselves.

use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::page::StoredJustification;

use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::guard::{ConsentError, require_active_consent};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::tenant_sql;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

pub(crate) const PROVIDER: TalentPool = TalentPool;

pub(crate) struct TalentPool;

/// In the pool means that a search can return the candidate: both consents are active (the
/// glossary's definition), whether or not the profile is built yet.
const EXPORT: &str = "\
SELECT desired_pay_min_cents, desired_pay_currency, desired_pay_period, desired_contract_types
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// `$4` is the candidate's own export: it names a job only while the job is open, so it never
/// holds the text of a draft.
const SUGGESTIONS: &str = "\
SELECT s.job_id, s.status, s.rank, s.justification::text AS justification,
       CASE WHEN NOT $4 OR j.status = 'open' THEN j.title END AS job_title,
       to_char(s.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
       to_char(s.decided_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS decided_at
FROM rediscovery_suggestions s
JOIN jobs j ON j.organization_id = s.organization_id
    AND j.business_unit_id = s.business_unit_id AND j.id = s.job_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.candidate_id = $3
ORDER BY s.created_at, s.id";

/// The embedding goes with its profile.
const ERASE: [&str; 3] = [
    "DELETE FROM rediscovery_suggestions
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM talent_refresh_claims
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM talent_profiles
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
];

/// One suggestion of the export: its justification without chip, criterion or distance (spec
/// §7.7), `null` once a purge emptied it.
fn suggestion(row: &PgRow) -> Result<Value, DbError> {
    let stored: Value = serde_json::from_str(row.try_get("justification")?)
        .map_err(|_| DbError::Query("a stored justification does not parse".into()))?;
    let justification = match stored.as_object() {
        Some(members) if members.is_empty() => Value::Null,
        _ => {
            let stored: StoredJustification = serde_json::from_value(stored)
                .map_err(|_| DbError::Query("a stored justification does not parse".into()))?;
            json!(stored.for_export())
        }
    };
    Ok(json!({
        "job_id": row.try_get::<Uuid, _>("job_id")?,
        "job_title": row.try_get::<Option<String>, _>("job_title")?,
        "status": row.try_get::<String, _>("status")?,
        "rank": row.try_get::<i32, _>("rank")?,
        "created_at": row.try_get::<String, _>("created_at")?,
        "decided_at": row.try_get::<Option<String>, _>("decided_at")?,
        "justification": justification,
    }))
}

impl CandidateDataProvider for TalentPool {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "talent_profiles",
            "talent_profile_embeddings",
            "talent_refresh_claims",
            "rediscovery_suggestions",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let unit = candidate.business_unit_id;
            let id = candidate.candidate_id;
            let in_pool =
                match require_active_consent(tx, unit, id, Purpose::TalentPool, candidate.at).await
                {
                    Ok(_) => true,
                    Err(ConsentError::Database(error)) => return Err(error.into()),
                    Err(_) => false,
                };
            let in_pool = in_pool
                && match require_active_consent(tx, unit, id, Purpose::AiScoring, candidate.at)
                    .await
                {
                    Ok(_) => true,
                    Err(ConsentError::Database(error)) => return Err(error.into()),
                    Err(_) => false,
                };
            let row = sqlx::query(&tenant_sql(EXPORT))
                .bind(tx.organization_id().as_uuid())
                .bind(unit.as_uuid())
                .bind(id.as_uuid())
                .fetch_optional(tx.conn())
                .await
                .map_err(DbError::from)?
                .ok_or(PrivacyError::NotFound)?;
            let minimum: Option<i64> = row
                .try_get("desired_pay_min_cents")
                .map_err(DbError::from)?;
            let currency: Option<String> =
                row.try_get("desired_pay_currency").map_err(DbError::from)?;
            let period: Option<String> =
                row.try_get("desired_pay_period").map_err(DbError::from)?;
            let contract_types: Vec<String> = row
                .try_get("desired_contract_types")
                .map_err(DbError::from)?;
            // The three pay columns are set together.
            let pay = minimum.map_or(
                Value::Null,
                |minimum| json!({ "min_cents": minimum, "currency": currency, "period": period }),
            );
            let own = matches!(audience, ExportAudience::Candidate(_));
            let mut suggestions = Vec::new();
            for row in sqlx::query(&tenant_sql(SUGGESTIONS))
                .bind(tx.organization_id().as_uuid())
                .bind(unit.as_uuid())
                .bind(id.as_uuid())
                .bind(own)
                .fetch_all(tx.conn())
                .await
                .map_err(DbError::from)?
            {
                suggestions.push(suggestion(&row)?);
            }
            Ok(Map::from_iter([(
                "talent_pool".to_owned(),
                json!({
                    "in_talent_pool": in_pool,
                    "desired_pay": pay,
                    "desired_contract_types": contract_types,
                    "rediscovery_suggestions": suggestions,
                }),
            )]))
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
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
