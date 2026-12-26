//! The candidate data registry's claim on the talent index (talent pool search spec §7.7; ADR
//! 0012 section 5): the profile, its embedding, the claim of a refresh in flight, and the job
//! preferences in the export. Anonymization of the candidate nulls the preferences themselves.

use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use sqlx::Row;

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

/// The embedding goes with its profile.
const ERASE: [&str; 2] = [
    "DELETE FROM talent_refresh_claims
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM talent_profiles
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
];

impl CandidateDataProvider for TalentPool {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "talent_profiles",
            "talent_profile_embeddings",
            "talent_refresh_claims",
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
            Ok(Map::from_iter([(
                "talent_pool".to_owned(),
                json!({
                    "in_talent_pool": in_pool,
                    "desired_pay": pay,
                    "desired_contract_types": contract_types,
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
