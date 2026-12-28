//! `business_units`, read and changed through the caller's own tenant transaction.
//!
//! Every query that addresses one unit filters on both the transaction's organization and the
//! unit's ID (REL-01, ADR 0003 §1). [`list`], which spans units, takes the caller's
//! [`BusinessUnitFilter`].

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::auth::permissions::BusinessUnitFilter;
use crate::business_units::{BrandingConfig, IndustryVertical, ValidBusinessUnit};
use crate::country_packs::DistanceUnit;
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

/// A business unit of the caller's organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusinessUnit {
    pub id: BusinessUnitId,
    pub name: String,
    pub country_code: String,
    /// Normalized by the country's pack.
    pub tax_id: Option<String>,
    pub currency_code: String,
    pub distance_unit: DistanceUnit,
    pub is_external_client: bool,
    pub branding_config: BrandingConfig,
    /// The controller's privacy contact shown in notices, lowercased.
    pub privacy_contact_email: Option<String>,
    /// The unit's retention after last activity, in days; `None` is the Country Pack default.
    pub retention_days: Option<u32>,
    pub industry_vertical: Option<IndustryVertical>,
    pub company_summary: Option<String>,
    pub website_url: Option<String>,
    pub archived_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl BusinessUnit {
    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }
}

/// Writing a unit failed.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// Another non-archived unit of the organization has this name, compared case-insensitively.
    #[error("a business unit with this name already exists")]
    NameTaken,
    /// Another unit of the organization has this career site slug.
    #[error("the career site slug is taken")]
    SlugTaken,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for WriteError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &err
            && db.constraint() == Some("business_units_active_name_idx")
        {
            return Self::NameTaken;
        }
        if let sqlx::Error::Database(db) = &err
            && db.constraint() == Some("business_units_career_site_slug_idx")
        {
            return Self::SlugTaken;
        }
        Self::Database(err.into())
    }
}

/// The columns every `SELECT` reads, in the shape [`read`] expects.
macro_rules! columns {
    () => {
        "id, name, country_code, tax_id, currency_code, distance_unit, is_external_client,
       branding_config::text AS branding_config, privacy_contact_email, retention_days,
       industry_vertical, company_summary, website_url,
       (extract(epoch FROM archived_at) * 1000000)::bigint AS archived_at,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at"
    };
}

const LIST: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM business_units
WHERE /*tenant*/organization_id = $1 AND ($2 OR archived_at IS NULL)
  AND ($3::uuid[] IS NULL OR id = ANY($3))
ORDER BY lower(name), id"
);

const GET: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = $2"
);

const CAREER_SITE_SLUG: &str = "\
SELECT career_site_slug FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = $2";

const SET_CAREER_SITE_SLUG: &str = "\
UPDATE business_units SET career_site_slug = $3
WHERE /*tenant*/organization_id = $1 AND id = $2";

// Retention updates hold this lock while waiting for candidates. Key-share locks for
// references to the unit (such as portal audit rows) must be able to proceed.
const GET_FOR_NO_KEY_UPDATE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR NO KEY UPDATE"
);

const GET_MANY: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = ANY($2)"
);

const INSERT: &str = "\
INSERT INTO business_units (
    id, organization_id, name, country_code, tax_id, currency_code, distance_unit,
    is_external_client, branding_config, privacy_contact_email, retention_days, created_at,
    industry_vertical, company_summary, website_url
) VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9::jsonb, $10, $12, to_timestamp($11::float8 / 1000000),
    $13, $14, $15)";

const UPDATE: &str = "\
UPDATE business_units
SET name = $3, country_code = $4, tax_id = $5, currency_code = $6, distance_unit = $7,
    is_external_client = $8, branding_config = $9::jsonb, privacy_contact_email = $10,
    retention_days = $11, industry_vertical = $12, company_summary = $13, website_url = $14
WHERE /*tenant*/organization_id = $1 AND id = $2";

const ARCHIVE: &str = "\
UPDATE business_units SET archived_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND archived_at IS NULL";

const UNARCHIVE: &str = "\
UPDATE business_units SET archived_at = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2 AND archived_at IS NOT NULL";

const COUNTRY: &str = "\
SELECT country_code FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = $2";

const COUNTRY_FOR_SHARE: &str = "\
SELECT country_code FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR SHARE";

const RETENTION_FOR_SHARE: &str = "\
SELECT country_code, retention_days FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR SHARE";

const IS_ARCHIVED: &str = "\
SELECT archived_at IS NOT NULL FROM business_units
WHERE /*tenant*/organization_id = $1 AND id = $2";

const COUNT_ACTIVE: &str = "\
SELECT count(*) FROM business_units
WHERE /*tenant*/organization_id = $1 AND archived_at IS NULL";

/// The queries that address one unit by its ID. The REL-01 test runs each of them through this
/// module's functions and proves they filter on both the organization and the unit.
pub const UNIT_QUERIES: [&str; 12] = [
    CAREER_SITE_SLUG,
    SET_CAREER_SITE_SLUG,
    GET,
    GET_FOR_NO_KEY_UPDATE,
    INSERT,
    UPDATE,
    ARCHIVE,
    UNARCHIVE,
    COUNTRY,
    COUNTRY_FOR_SHARE,
    RETENTION_FOR_SHARE,
    IS_ARCHIVED,
];

fn read(row: PgRow) -> Result<BusinessUnit, DbError> {
    let unit: String = row.try_get("distance_unit")?;
    let branding: String = row.try_get("branding_config")?;
    let archived_at: Option<i64> = row.try_get("archived_at")?;
    Ok(BusinessUnit {
        id: BusinessUnitId::from_uuid(row.try_get("id")?),
        name: row.try_get("name")?,
        country_code: row.try_get("country_code")?,
        tax_id: row.try_get("tax_id")?,
        currency_code: row.try_get("currency_code")?,
        distance_unit: DistanceUnit::parse(&unit)
            .ok_or_else(|| DbError::Query(Box::new(UnknownValue("distance_unit"))))?,
        is_external_client: row.try_get("is_external_client")?,
        branding_config: serde_json::from_str(&branding)
            .map_err(|_| DbError::Query(Box::new(UnknownValue("branding_config"))))?,
        privacy_contact_email: row.try_get("privacy_contact_email")?,
        retention_days: row
            .try_get::<Option<i32>, _>("retention_days")?
            .map(|days| u32::try_from(days).map_err(|_| UnknownValue("retention_days")))
            .transpose()
            .map_err(|error| DbError::Query(Box::new(error)))?,
        industry_vertical: row
            .try_get::<Option<String>, _>("industry_vertical")?
            .map(|value| {
                IndustryVertical::parse(&value)
                    .ok_or_else(|| DbError::Query(Box::new(UnknownValue("industry_vertical"))))
            })
            .transpose()?,
        company_summary: row.try_get("company_summary")?,
        website_url: row.try_get("website_url")?,
        archived_at: archived_at.map(from_micros),
        created_at: from_micros(row.try_get("created_at")?),
    })
}

/// The units of the transaction's organization that `filter` lets the caller read, by name.
/// Archived units only when `include_archived`.
pub async fn list(
    tx: &mut TenantTx,
    filter: &BusinessUnitFilter,
    include_archived: bool,
) -> Result<Vec<BusinessUnit>, DbError> {
    let organization_id = tx.organization_id();
    let only: Option<Vec<uuid::Uuid>> = match filter {
        BusinessUnitFilter::All => None,
        BusinessUnitFilter::Only(ids) => Some(ids.iter().map(|id| id.as_uuid()).collect()),
    };
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .bind(include_archived)
        .bind(only)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// One unit of the transaction's organization, archived or not, or `None` (also for a unit of
/// another organization).
pub async fn get(tx: &mut TenantTx, id: BusinessUnitId) -> Result<Option<BusinessUnit>, DbError> {
    fetch_unit(tx, GET, id).await
}

/// The units of the transaction's organization among `ids`, archived or not, in one statement
/// whatever the number of IDs. An ID that is unknown, or belongs to another organization, is
/// missing from the result.
pub async fn get_many(
    tx: &mut TenantTx,
    ids: &[BusinessUnitId],
) -> Result<Vec<BusinessUnit>, DbError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let organization_id = tx.organization_id();
    let ids: Vec<uuid::Uuid> = ids.iter().map(|id| id.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(GET_MANY))
        .bind(organization_id.as_uuid())
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// [`get`] with a `FOR NO KEY UPDATE` lock held until the transaction ends. This waits for
/// an uncommitted change to the unit while allowing foreign-key checks to reference it.
pub async fn get_for_update(
    tx: &mut TenantTx,
    id: BusinessUnitId,
) -> Result<Option<BusinessUnit>, DbError> {
    fetch_unit(tx, GET_FOR_NO_KEY_UPDATE, id).await
}

async fn fetch_unit(
    tx: &mut TenantTx,
    query: &'static str,
    id: BusinessUnitId,
) -> Result<Option<BusinessUnit>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read).transpose()
}

/// The public slug of one unit's career site, or `None` before it is set.
pub async fn career_site_slug(
    tx: &mut TenantTx,
    id: BusinessUnitId,
) -> Result<Option<String>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(CAREER_SITE_SLUG))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    match row {
        Some(row) => Ok(row.try_get("career_site_slug")?),
        None => Ok(None),
    }
}

/// Stores a validated slug. [`WriteError::SlugTaken`] when another unit holds it.
pub async fn set_career_site_slug(
    tx: &mut TenantTx,
    id: BusinessUnitId,
    slug: &str,
) -> Result<(), WriteError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(SET_CAREER_SITE_SLUG))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(slug)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The country code of one unit of the transaction's organization, or `None`, read as of now
/// without a lock.
pub async fn country_code(
    tx: &mut TenantTx,
    id: BusinessUnitId,
) -> Result<Option<String>, DbError> {
    fetch_country(tx, COUNTRY, id).await
}

/// Whether the unit is archived, so offline to the public; a unit that is not found counts as
/// archived. A plain read: the unit's row is not locked, because a retention update holds it
/// while it waits for candidates.
pub async fn is_archived(tx: &mut TenantTx, id: BusinessUnitId) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let archived = sqlx::query_scalar(&tenant_sql(IS_ARCHIVED))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(archived.unwrap_or(true))
}

/// [`country_code`], with the unit's row held in `FOR SHARE` mode until the transaction ends: a
/// concurrent [`update`] of the unit waits for this transaction, and this read waits for an
/// uncommitted one.
pub async fn country_code_for_share(
    tx: &mut TenantTx,
    id: BusinessUnitId,
) -> Result<Option<String>, DbError> {
    fetch_country(tx, COUNTRY_FOR_SHARE, id).await
}

async fn fetch_country(
    tx: &mut TenantTx,
    query: &'static str,
    id: BusinessUnitId,
) -> Result<Option<String>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

/// A unit's country and its own retention setting, with the unit's row held in `FOR SHARE`
/// mode until the transaction ends, as [`country_code_for_share`] does.
pub async fn retention_for_share(
    tx: &mut TenantTx,
    id: BusinessUnitId,
) -> Result<Option<(String, Option<u32>)>, DbError> {
    let organization_id = tx.organization_id();
    let row: Option<(String, Option<i32>)> = sqlx::query_as(&tenant_sql(RETENTION_FOR_SHARE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|(country, days)| {
        let days = days
            .map(|days| u32::try_from(days).map_err(|_| UnknownValue("retention_days")))
            .transpose()
            .map_err(|error| DbError::Query(Box::new(error)))?;
        Ok((country, days))
    })
    .transpose()
}

/// The column value of a validated retention setting, which lies inside a pack's bounds.
fn days_column(days: u32) -> i32 {
    i32::try_from(days).unwrap_or(i32::MAX)
}

/// Creates a unit in the transaction's organization.
pub async fn create(
    tx: &mut TenantTx,
    id: BusinessUnitId,
    unit: &ValidBusinessUnit,
    now: Timestamp,
) -> Result<BusinessUnit, WriteError> {
    let organization_id = tx.organization_id();
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(&unit.name)
        .bind(unit.country.as_str())
        .bind(unit.tax_id.as_deref())
        .bind(&unit.currency_code)
        .bind(unit.distance_unit.as_str())
        .bind(unit.is_external_client)
        .bind(branding_json(&unit.branding_config))
        .bind(unit.privacy_contact_email.as_deref())
        .bind(micros(now))
        .bind(unit.retention_days.map(days_column))
        .bind(unit.industry_vertical.map(IndustryVertical::as_str))
        .bind(unit.company_summary.as_deref())
        .bind(unit.website_url.as_deref())
        .execute(tx.conn())
        .await?;
    Ok(get(tx, id).await?.expect("the unit was just created"))
}

/// Replaces every editable field of one unit of the transaction's organization. `None` when the
/// unit is not there.
pub async fn update(
    tx: &mut TenantTx,
    id: BusinessUnitId,
    unit: &ValidBusinessUnit,
) -> Result<Option<BusinessUnit>, WriteError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(UPDATE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(&unit.name)
        .bind(unit.country.as_str())
        .bind(unit.tax_id.as_deref())
        .bind(&unit.currency_code)
        .bind(unit.distance_unit.as_str())
        .bind(unit.is_external_client)
        .bind(branding_json(&unit.branding_config))
        .bind(unit.privacy_contact_email.as_deref())
        .bind(unit.retention_days.map(days_column))
        .bind(unit.industry_vertical.map(IndustryVertical::as_str))
        .bind(unit.company_summary.as_deref())
        .bind(unit.website_url.as_deref())
        .execute(tx.conn())
        .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    Ok(get(tx, id).await?)
}

/// Archives one active unit of the transaction's organization at `now`. Returns whether it
/// changed (`false` for an archived unit or a unit that is not there).
pub async fn archive(
    tx: &mut TenantTx,
    id: BusinessUnitId,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(ARCHIVE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Unarchives one archived unit of the transaction's organization. Returns whether it changed.
pub async fn unarchive(tx: &mut TenantTx, id: BusinessUnitId) -> Result<bool, WriteError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(UNARCHIVE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// How many units of the transaction's organization are not archived.
pub async fn count_active(tx: &mut TenantTx) -> Result<i64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(COUNT_ACTIVE))
        .bind(organization_id.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

fn branding_json(branding: &BrandingConfig) -> String {
    serde_json::to_string(branding).expect("branding always serializes")
}

/// A stored value outside what this build understands: the schema and the code disagree.
#[derive(Debug, thiserror::Error)]
#[error("business_units.{0} holds a value this build does not know")]
struct UnknownValue(&'static str);
