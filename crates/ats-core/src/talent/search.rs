//! The ranked statement of the talent search (spec §§6.3 and 6.5; ADR 0012 section 3): consent,
//! filters, both branches, Reciprocal Rank Fusion and the keyset page, in one statement. It locks
//! no row and reads no contact and no parse: the page's guard comes after it.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::DbError;
use crate::geo::LatLon;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

/// The constant of Reciprocal Rank Fusion.
pub const RRF_K: i64 = 60;
/// The most candidates a branch ranks.
pub const BRANCH_DEPTH: i64 = 200;
/// The most candidates a result holds.
pub const MAX_RESULTS: i64 = 200;

const SEARCH: &str = include_str!("search.sql");

/// A job's pay ceiling.
#[derive(Debug, Clone, Copy)]
pub struct PayCeiling<'a> {
    pub max_cents: i64,
    pub currency: &'a str,
    /// The pay periods of the ceiling in a year: 1 for `year`, 12 for `month`, and so on.
    pub periods_per_year: i64,
}

/// The embedding of a query, under the configuration that made it.
#[derive(Debug, Clone, Copy)]
pub struct QueryVector<'a> {
    pub values: &'a [f32],
    pub config_digest: &'a str,
}

/// The eligibility filters. An unset member filters nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filters<'a> {
    pub skill_keys: &'a [String],
    pub min_years: Option<i32>,
    pub max_years: Option<i32>,
    pub country_code: Option<&'a str>,
    /// A centre and a radius in kilometres.
    pub within: Option<(LatLon, f64)>,
    pub pay: Option<PayCeiling<'a>>,
    pub contract_types: &'a [String],
}

/// The sort key of a result, which a cursor seals. For a search with a branch it is the fused
/// score and the best branch rank; for a filter-only search, the months of experience and zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortKey {
    pub k1: i64,
    pub k2: i64,
    pub candidate_id: CandidateId,
}

#[derive(Debug, Clone, Copy)]
pub struct SearchQuery<'a> {
    pub business_unit_id: BusinessUnitId,
    /// The instant consent is evaluated at.
    pub now: Timestamp,
    pub filters: Filters<'a>,
    /// The words of the full-text branch; `None` has no such branch.
    pub text: Option<&'a str>,
    /// `None` has no semantic branch.
    pub vector: Option<QueryVector<'a>>,
    /// Only results strictly after this key.
    pub after: Option<SortKey>,
    /// The most rows to return.
    pub rows: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SemanticMatch {
    pub rank: u32,
    /// The cosine distance to the query.
    pub distance: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidate {
    /// The position in the whole result, whatever the cursor.
    pub rank: u32,
    pub key: SortKey,
    pub semantic: Option<SemanticMatch>,
    pub text_rank: Option<u32>,
    pub experience_months: i32,
    /// The grants the profile was built under, which the page's guard compares.
    pub ai_scoring_grant_id: Uuid,
    pub talent_pool_grant_id: Uuid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub semantic_matches: u32,
    pub text_matches: u32,
    /// The size of the whole result, at most [`MAX_RESULTS`].
    pub total: u32,
    pub candidates: Vec<RankedCandidate>,
}

fn count(row: &PgRow, column: &str) -> Result<u32, DbError> {
    u32::try_from(row.try_get::<i64, _>(column)?)
        .map_err(|_| DbError::Query(format!("{column} is out of range").into()))
}

fn optional_count(row: &PgRow, column: &str) -> Result<Option<u32>, DbError> {
    row.try_get::<Option<i64>, _>(column)?
        .map(u32::try_from)
        .transpose()
        .map_err(|_| DbError::Query(format!("{column} is out of range").into()))
}

/// Ranks the eligible profiles of one unit.
pub async fn ranked(tx: &mut TenantTx, query: &SearchQuery<'_>) -> Result<Ranked, DbError> {
    let organization = tx.organization_id();
    let filters = query.filters;
    let vector = query
        .vector
        .map(|v| serde_json::to_string(v.values))
        .transpose()
        .map_err(|_| DbError::Query("a vector does not serialize".into()))?;
    let dimensions = query
        .vector
        .map(|v| i32::try_from(v.values.len()).unwrap_or(i32::MAX));
    let sql = tenant_sql(SEARCH);
    let rows = sqlx::query(&sql)
        .bind(organization.as_uuid())
        .bind(query.business_unit_id.as_uuid())
        .bind(query.now.to_string())
        .bind(filters.skill_keys)
        .bind(filters.min_years)
        .bind(filters.max_years)
        .bind(filters.country_code)
        .bind(filters.within.map(|(centre, _)| centre.latitude))
        .bind(filters.within.map(|(centre, _)| centre.longitude))
        .bind(filters.within.map(|(_, radius)| radius))
        .bind(filters.pay.map(|pay| pay.max_cents))
        .bind(filters.pay.map(|pay| pay.currency))
        .bind(filters.pay.map(|pay| pay.periods_per_year))
        .bind(filters.contract_types)
        .bind(query.text)
        .bind(vector)
        .bind(query.vector.map(|v| v.config_digest))
        .bind(dimensions)
        .bind(query.after.map(|key| key.k1))
        .bind(query.after.map(|key| key.k2))
        .bind(query.after.map(|key| key.candidate_id.as_uuid()))
        .bind(i64::from(query.rows))
        .bind(query.text.is_some() || query.vector.is_some())
        .bind(RRF_K)
        .bind(BRANCH_DEPTH)
        .bind(MAX_RESULTS)
        .fetch_all(tx.conn())
        .await?;

    // The statement always returns at least the row of its counts.
    let first = rows
        .first()
        .ok_or_else(|| DbError::Query("the search answered no row".into()))?;
    let mut result = Ranked {
        semantic_matches: count(first, "sem_n")?,
        text_matches: count(first, "txt_n")?,
        total: count(first, "total")?,
        candidates: Vec::with_capacity(rows.len()),
    };
    for row in &rows {
        let Some(candidate) = row.try_get::<Option<Uuid>, _>("candidate_id")? else {
            continue;
        };
        let semantic = match (
            optional_count(row, "sem_rnk")?,
            row.try_get::<Option<f64>, _>("distance")?,
        ) {
            (Some(rank), Some(distance)) => Some(SemanticMatch { rank, distance }),
            _ => None,
        };
        result.candidates.push(RankedCandidate {
            rank: count(row, "pos")?,
            key: SortKey {
                k1: row.try_get("k1")?,
                k2: row.try_get("k2")?,
                candidate_id: CandidateId::from_uuid(candidate),
            },
            semantic,
            text_rank: optional_count(row, "txt_rnk")?,
            experience_months: row.try_get("experience_months")?,
            ai_scoring_grant_id: row.try_get("ai_scoring_grant_id")?,
            talent_pool_grant_id: row.try_get("talent_pool_grant_id")?,
        });
    }
    Ok(result)
}
