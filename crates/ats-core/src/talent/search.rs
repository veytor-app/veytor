//! The ranked statement of the talent search (spec §§6.3 and 6.5; ADR 0012 section 3): consent,
//! filters, both branches, Reciprocal Rank Fusion and the keyset page, in one statement. It locks
//! no row and reads no contact and no parse: the page's guard comes after it.
//!
//! The semantic branch has two forms (ADR 0012 section 2). The exact form orders every eligible
//! embedding. The indexed form walks the scope's dedicated HNSW index, only once the registry
//! calls that index ready; a short indexed branch is computed again in the exact form.

use std::sync::LazyLock;

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::DbError;
use crate::geo::LatLon;
use crate::ids::{BusinessUnitId, CandidateId, JobId};
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

/// The constant of Reciprocal Rank Fusion.
pub const RRF_K: i64 = 60;
/// The most candidates a branch ranks.
pub const BRANCH_DEPTH: i64 = 200;
/// The most candidates a result holds.
pub const MAX_RESULTS: i64 = 200;

/// The dimensions with an index, and the type the index casts them to.
const INDEXED: [(usize, &str); 4] = [
    (768, "vector(768)"),
    (1024, "vector(1024)"),
    (1536, "vector(1536)"),
    (3072, "halfvec(3072)"),
];
/// The settings of the indexed statement, so a server default cannot change its answer.
const INDEXED_SETTINGS: &str = "SELECT set_config('hnsw.ef_search', '200', true),
    set_config('hnsw.iterative_scan', 'strict_order', true),
    set_config('hnsw.max_scan_tuples', '20000', true),
    set_config('enable_seqscan', 'off', true)";

/// The consent predicate of ADR 0012 section 5 on both stored grants of a row.
const CONSENTED: &str = "talvoro_consent_active($1, $2, candidate_id, 'talent_pool',
              talent_pool_grant_id, $3::text::timestamptz)
          AND talvoro_consent_active($1, $2, candidate_id, 'ai_scoring',
              ai_scoring_grant_id, $3::text::timestamptz)";

fn render(semantic: &str) -> String {
    include_str!("search.sql")
        .replace("{semantic}", semantic)
        .replace("{consented}", CONSENTED)
}

static EXACT: LazyLock<String> = LazyLock::new(|| render(include_str!("search_exact.sql")));
/// In the order of [`INDEXED`].
static INDEXED_TEXTS: LazyLock<[String; 4]> = LazyLock::new(|| {
    INDEXED.map(|(dimensions, cast)| {
        render(
            &include_str!("search_indexed.sql")
                .replace("{cast}", cast)
                .replace("{dimensions}", &dimensions.to_string()),
        )
    })
});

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
    /// A rediscovery run's job: its applicants and decided suggestions are left out.
    pub without_job: Option<JobId>,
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
    /// Never walk an index: set once a request had to repair a short indexed branch.
    pub exact_only: bool,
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
    /// The indexed branch was short, so this is the exact form's answer.
    pub repaired: bool,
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

/// Ranks the eligible profiles of one unit: through the scope's index when it is ready, else
/// exactly.
pub async fn ranked(tx: &mut TenantTx, query: &SearchQuery<'_>) -> Result<Ranked, DbError> {
    if !query.exact_only
        && let Some(indexed) = ranked_indexed(tx, query).await?
    {
        if i64::from(indexed.semantic_matches) >= BRANCH_DEPTH {
            return Ok(indexed);
        }
        // A filtered scan stops at its limit of tuples and says nothing (ADR 0012 section 2).
        tracing::info!(
            metric = "talent_search_exact_fallback_total",
            "a short indexed talent search is computed again exactly"
        );
        let mut exact = run(tx, query, &EXACT).await?;
        exact.repaired = true;
        return Ok(exact);
    }
    run(tx, query, &EXACT).await
}

/// The indexed statement alone, with no repair of a short branch; `None` when the query has no
/// vector or its scope has no ready index. The settings it needs end with it.
pub async fn ranked_indexed(
    tx: &mut TenantTx,
    query: &SearchQuery<'_>,
) -> Result<Option<Ranked>, DbError> {
    let Some(text) = indexed_text(tx, query).await? else {
        return Ok(None);
    };
    set_indexed(tx).await?;
    let ranked = run(tx, query, text).await?;
    restore_settings(tx).await?;
    Ok(Some(ranked))
}

async fn set_indexed(tx: &mut TenantTx) -> Result<(), DbError> {
    sqlx::query("SAVEPOINT talent_indexed")
        .execute(tx.conn())
        .await?;
    sqlx::query(INDEXED_SETTINGS).execute(tx.conn()).await?;
    Ok(())
}

/// Nothing was written since [`set_indexed`], so its rollback only restores the settings.
async fn restore_settings(tx: &mut TenantTx) -> Result<(), DbError> {
    sqlx::query("ROLLBACK TO SAVEPOINT talent_indexed")
        .execute(tx.conn())
        .await?;
    sqlx::query("RELEASE SAVEPOINT talent_indexed")
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The plan of the statement that [`ranked`] runs first, under `options` of `EXPLAIN`.
#[cfg(feature = "test-support")]
pub async fn explain(
    tx: &mut TenantTx,
    query: &SearchQuery<'_>,
    options: &str,
) -> Result<serde_json::Value, DbError> {
    let indexed = match query.exact_only {
        true => None,
        false => indexed_text(tx, query).await?,
    };
    if indexed.is_some() {
        set_indexed(tx).await?;
    }
    let sql = format!("EXPLAIN ({options}) {}", indexed.unwrap_or(&EXACT));
    let plan = fetch(tx, query, &sql).await?[0].try_get(0)?;
    if indexed.is_some() {
        restore_settings(tx).await?;
    }
    Ok(plan)
}

/// The indexed text of the query's dimension, when the registry holds a ready index of exactly
/// this unit, configuration and dimension.
async fn indexed_text(
    tx: &mut TenantTx,
    query: &SearchQuery<'_>,
) -> Result<Option<&'static str>, DbError> {
    let Some(vector) = query.vector else {
        return Ok(None);
    };
    let Some(position) = INDEXED
        .iter()
        .position(|(dimensions, _)| *dimensions == vector.values.len())
    else {
        return Ok(None);
    };
    let organization = tx.organization_id().as_uuid();
    let ready: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM talent_hnsw_indexes
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
               AND config_digest = $3 AND dimensions = $4 AND state = 'ready')",
    ))
    .bind(organization)
    .bind(query.business_unit_id.as_uuid())
    .bind(vector.config_digest)
    .bind(i32::try_from(INDEXED[position].0).unwrap_or(i32::MAX))
    .fetch_one(tx.conn())
    .await?;
    Ok(ready.then(|| INDEXED_TEXTS[position].as_str()))
}
/// Binds the statement's parameters to `sql`, a text of it or its `EXPLAIN`.
async fn fetch(
    tx: &mut TenantTx,
    query: &SearchQuery<'_>,
    sql: &str,
) -> Result<Vec<PgRow>, DbError> {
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
    Ok(sqlx::query(sql)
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
        .bind(filters.without_job.map(JobId::as_uuid))
        .fetch_all(tx.conn())
        .await?)
}

/// Runs one text of the statement.
async fn run(
    tx: &mut TenantTx,
    query: &SearchQuery<'_>,
    text: &'static str,
) -> Result<Ranked, DbError> {
    let rows = fetch(tx, query, &tenant_sql(text)).await?;

    // The statement always returns at least the row of its counts.
    let first = rows
        .first()
        .ok_or_else(|| DbError::Query("the search answered no row".into()))?;
    let mut result = Ranked {
        semantic_matches: count(first, "sem_n")?,
        text_matches: count(first, "txt_n")?,
        total: count(first, "total")?,
        candidates: Vec::with_capacity(rows.len()),
        repaired: false,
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
