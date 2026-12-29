//! The public reads of open jobs (job requisitions spec §7.6; ADR 0005 §2), in a
//! [`PublicReadTx`]: a read-only transaction scoped to one organization, which no other
//! repository function accepts.
//!
//! The SQL of every job read has `status = 'open'` and a unit that is not archived in its
//! `WHERE` clause, and selects only the
//! columns of the public shapes (never `SELECT *`): nothing is filtered in Rust after loading,
//! and the weights, scorecard, approvals, openings, and user IDs are never read. Only the
//! application form reads the knockout questions. The business unit is joined only for its public display name.

use jiff::Timestamp;
use serde::Deserialize;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::jobs::drafts::ListCursor;
use crate::jobs::{JobLanguage, KnockoutQuestion, SalaryPeriod, WorkplaceType};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::PublicReadTx;

/// What a job posting adds to the summary: read by the single read and the feed.
macro_rules! posting_columns {
    () => {
        "j.location_postal_code, b.website_url,
       (extract(epoch FROM j.valid_through) * 1000000)::bigint AS valid_through"
    };
}

/// The public columns shared by the list and the single read.
macro_rules! summary_columns {
    () => {
        "j.id, j.title, j.language, j.contract_type, j.workplace_type, j.location_country_code,
       j.location_subdivision_code, j.location_city, j.salary_min_cents, j.salary_max_cents,
       j.currency, j.salary_period, o.name AS organization_name,
       coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name,
       j.department,
       CASE WHEN EXISTS (
           SELECT 1 FROM career_site_revisions r
           WHERE r.organization_id = j.organization_id
             AND r.business_unit_id = j.business_unit_id AND r.status = 'published'
       ) THEN b.career_site_slug END AS career_site_slug,
       (extract(epoch FROM j.opened_at) * 1000000)::bigint AS opened_at"
    };
}
pub(super) use summary_columns;

/// The criteria of the job, in order, with the public members only.
macro_rules! requirements_column {
    () => {
        "ARRAY(SELECT jsonb_build_object(
           'name', criterion -> 'name',
           'description', coalesce(criterion -> 'description', '\"\"'::jsonb),
           'must_have', coalesce(criterion -> 'must_have', 'false'::jsonb)
       )
       FROM jsonb_array_elements(j.requirements_json -> 'criteria')
           WITH ORDINALITY AS requirements(criterion, position)
       ORDER BY position) AS requirements"
    };
}

const LIST_OPEN: &str = concat!(
    "SELECT ",
    summary_columns!(),
    "
FROM jobs j
JOIN business_units b ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
JOIN organizations o ON o.id = j.organization_id
WHERE /*tenant*/j.organization_id = $1 AND j.status = 'open'
  AND b.archived_at IS NULL
  AND ($2::bigint IS NULL
       OR (j.opened_at, j.id) < (to_timestamp($2::float8 / 1000000), $3::uuid))
  AND ($5::text IS NULL OR b.career_site_slug = $5)
  AND ($6::text IS NULL OR j.location_country_code = $6)
  AND ($7::text IS NULL OR j.department = $7)
ORDER BY j.opened_at DESC, j.id DESC
LIMIT $4"
);

const FEED: &str = concat!(
    "SELECT ",
    summary_columns!(),
    ", j.description, o.slug AS organization_slug,
       ",
    requirements_column!(),
    ", ",
    posting_columns!(),
    "
FROM jobs j
JOIN business_units b ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
JOIN organizations o ON o.id = j.organization_id
WHERE /*tenant*/j.organization_id = $1 AND j.status = 'open'
  AND b.archived_at IS NULL
  AND ($2::text IS NULL OR b.career_site_slug = $2)
  AND (j.valid_through IS NULL
       OR j.valid_through > timestamptz 'epoch' + $3::bigint * interval '1 microsecond')
ORDER BY j.opened_at DESC, j.id DESC
LIMIT $4"
);

const ORGANIZATION_WITH_OPEN_JOBS: &str = "
SELECT o.name
FROM organizations o
WHERE o.id = $1 AND EXISTS (
    SELECT 1 FROM jobs j
    JOIN business_units u ON u.organization_id = j.organization_id AND u.id = j.business_unit_id
    WHERE /*tenant*/j.organization_id = $1
      AND j.status = 'open' AND u.archived_at IS NULL
)";

const GET_OPEN: &str = concat!(
    "SELECT ",
    summary_columns!(),
    ", j.description, o.slug AS organization_slug,
       (SELECT r.career_site_schema_json -> 'theme' ->> 'logo_url'
          FROM career_site_revisions r
         WHERE r.organization_id = j.organization_id
           AND r.business_unit_id = j.business_unit_id AND r.status = 'published'
       ) AS logo_url, ",
    requirements_column!(),
    ", ",
    posting_columns!(),
    "
FROM jobs j
JOIN business_units b ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
JOIN organizations o ON o.id = j.organization_id
WHERE /*tenant*/j.organization_id = $1 AND j.status = 'open'
  AND b.archived_at IS NULL AND j.id = $2"
);

// The organization's name, when `$2` is the slug of one of its published sites, with the
// countries and departments of that unit's open jobs.
const PUBLISHED_SITE_FACETS: &str = "
SELECT o.name,
       ARRAY(SELECT DISTINCT j.location_country_code::text FROM jobs j
             WHERE j.organization_id = b.organization_id AND j.business_unit_id = b.id
               AND j.status = 'open' ORDER BY 1) AS countries,
       ARRAY(SELECT DISTINCT j.department FROM jobs j
             WHERE j.organization_id = b.organization_id AND j.business_unit_id = b.id
               AND j.status = 'open' AND j.department IS NOT NULL ORDER BY 1) AS departments
FROM business_units b
JOIN organizations o ON o.id = b.organization_id
WHERE /*tenant*/b.organization_id = $1 AND b.career_site_slug = $2 AND b.archived_at IS NULL
  AND EXISTS (
      SELECT 1 FROM career_site_revisions r
      WHERE r.organization_id = b.organization_id AND r.business_unit_id = b.id
        AND r.status = 'published'
  )";

const CLOSED_LANGUAGE: &str = "
SELECT j.language
FROM jobs j
JOIN business_units b ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
WHERE /*tenant*/j.organization_id = $1 AND j.id = $2
  AND j.status IN ('closed', 'filled') AND j.opened_at IS NOT NULL
  AND b.archived_at IS NULL";

const ORGANIZATION_NAME: &str = "
SELECT o.name FROM organizations o WHERE /*tenant*/o.id = $1";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 8] = [
    CLOSED_LANGUAGE,
    ORGANIZATION_NAME,
    FEED,
    LIST_OPEN,
    GET_OPEN,
    ORGANIZATION_WITH_OPEN_JOBS,
    PUBLISHED_SITE_FACETS,
    GET_FORM,
];

/// The filters of the public list; a `None` filters nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobFilters {
    pub career_site: Option<String>,
    pub country_code: Option<String>,
    pub department: Option<String>,
}

/// The values the open roles board of one site can filter by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFacets {
    pub countries: Vec<String>,
    pub departments: Vec<String>,
}

/// What the application form needs beyond the public page. The knockout questions are read with
/// their disqualifying answers only to compute the keyed `form_revision`; no public shape holds
/// an answer.
const GET_FORM: &str = "
SELECT j.business_unit_id, j.title, j.language, j.location_country_code,
       j.knockout_questions::text AS knockout_questions,
       b.name AS unit_name, b.country_code AS unit_country_code, b.privacy_contact_email,
       b.retention_days, o.name AS organization_name,
       coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name
FROM jobs j
JOIN business_units b ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
JOIN organizations o ON o.id = j.organization_id
WHERE /*tenant*/j.organization_id = $1 AND j.status = 'open'
  AND b.archived_at IS NULL AND j.id = $2";

/// The row behind an application form.
pub struct FormRow {
    pub business_unit_id: BusinessUnitId,
    pub title: String,
    pub language: JobLanguage,
    pub job_country: CountryCode,
    pub knockout_questions: Vec<KnockoutQuestion>,
    pub unit_name: String,
    pub unit_country: CountryCode,
    pub privacy_contact_email: Option<String>,
    pub retention_days: Option<u32>,
    pub organization_name: String,
    /// The unit's `branding_config.display_name`, else the organization's name.
    pub display_name: String,
}

/// The application form of the open job `id` of the transaction's organization.
pub async fn get_form(tx: &mut PublicReadTx, id: JobId) -> Result<Option<FormRow>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET_FORM))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let country = |column: &'static str| -> Result<CountryCode, DbError> {
        CountryCode::parse(&row.try_get::<String, _>(column)?).ok_or_else(|| unknown(column))
    };
    let questions: String = row.try_get("knockout_questions")?;
    let retention_days: Option<i32> = row.try_get("retention_days")?;
    Ok(Some(FormRow {
        business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
        title: row.try_get("title")?,
        language: JobLanguage::parse(&row.try_get::<String, _>("language")?)
            .ok_or_else(|| unknown("jobs.language"))?,
        job_country: country("location_country_code")?,
        knockout_questions: serde_json::from_str(&questions)
            .map_err(|_| unknown("jobs.knockout_questions"))?,
        unit_name: row.try_get("unit_name")?,
        unit_country: country("unit_country_code")?,
        privacy_contact_email: row.try_get("privacy_contact_email")?,
        retention_days: retention_days.and_then(|days| u32::try_from(days).ok()),
        organization_name: row.try_get("organization_name")?,
        display_name: row.try_get("display_name")?,
    }))
}

/// What the public list and page show of a job (spec §7.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicSummaryRow {
    pub id: JobId,
    pub title: String,
    pub language: JobLanguage,
    pub contract_type: Option<String>,
    pub workplace_type: WorkplaceType,
    pub country: CountryCode,
    pub subdivision: Option<String>,
    pub city: Option<String>,
    pub salary: Option<PublicSalaryRow>,
    pub currency: String,
    pub organization_name: String,
    /// The unit's `branding_config.display_name`, else the organization's name.
    pub display_name: String,
    pub department: Option<String>,
    /// The unit's slug when its site is published.
    pub career_site_slug: Option<String>,
    pub opened_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicSalaryRow {
    pub min_minor_units: i64,
    pub max_minor_units: i64,
    pub period: SalaryPeriod,
}

/// One criterion as the public sees it: no ID, no weight.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PublicRequirementRow {
    pub name: String,
    pub description: String,
    pub must_have: bool,
}

/// What only a job posting shows (career builder spec §5.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostingRow {
    pub postal_code: Option<String>,
    pub valid_through: Option<Timestamp>,
    /// The unit's website.
    pub website_url: Option<String>,
}

fn read_posting(row: &PgRow) -> Result<PostingRow, DbError> {
    Ok(PostingRow {
        postal_code: row.try_get("location_postal_code")?,
        valid_through: row
            .try_get::<Option<i64>, _>("valid_through")?
            .map(from_micros),
        website_url: row.try_get("website_url")?,
    })
}

/// A job's public page: its summary, description, and requirements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicJobRow {
    pub summary: PublicSummaryRow,
    pub posting: PostingRow,
    pub organization_slug: String,
    pub logo_url: Option<String>,
    pub description: String,
    pub requirements: Vec<PublicRequirementRow>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}

fn read_requirements(row: &PgRow) -> Result<Vec<PublicRequirementRow>, DbError> {
    let requirements: Vec<sqlx::types::Json<PublicRequirementRow>> = row.try_get("requirements")?;
    Ok(requirements.into_iter().map(|item| item.0).collect())
}

pub(super) fn read_summary(row: &PgRow) -> Result<PublicSummaryRow, DbError> {
    let text = |column: &'static str| -> Result<String, DbError> { Ok(row.try_get(column)?) };
    let min: Option<i64> = row.try_get("salary_min_cents")?;
    let max: Option<i64> = row.try_get("salary_max_cents")?;
    let period: Option<String> = row.try_get("salary_period")?;
    let salary = match (min, max, period) {
        (Some(min), Some(max), Some(period)) => Some(PublicSalaryRow {
            min_minor_units: min,
            max_minor_units: max,
            period: SalaryPeriod::parse(&period).ok_or_else(|| unknown("jobs.salary_period"))?,
        }),
        (None, None, None) => None,
        _ => return Err(unknown("jobs.salary_min_cents")),
    };
    let opened_at: Option<i64> = row.try_get("opened_at")?;
    Ok(PublicSummaryRow {
        id: JobId::from_uuid(row.try_get("id")?),
        title: text("title")?,
        language: JobLanguage::parse(&text("language")?).ok_or_else(|| unknown("jobs.language"))?,
        contract_type: row.try_get("contract_type")?,
        workplace_type: WorkplaceType::parse(&text("workplace_type")?)
            .ok_or_else(|| unknown("jobs.workplace_type"))?,
        country: CountryCode::parse(&text("location_country_code")?)
            .ok_or_else(|| unknown("jobs.location_country_code"))?,
        subdivision: row.try_get("location_subdivision_code")?,
        city: row.try_get("location_city")?,
        salary,
        currency: text("currency")?,
        organization_name: text("organization_name")?,
        display_name: text("display_name")?,
        department: row.try_get("department")?,
        career_site_slug: row.try_get("career_site_slug")?,
        // An open job has been approved (`opened_at` is set by a CHECK constraint).
        opened_at: from_micros(opened_at.ok_or_else(|| unknown("jobs.opened_at"))?),
    })
}

/// Up to `limit` open jobs of the transaction's organization, newest `opened_at` first,
/// starting after `after` (a cursor whose `created_at` is the job's `opened_at`).
pub async fn list_open(
    tx: &mut PublicReadTx,
    after: Option<ListCursor>,
    limit: u32,
    filters: &JobFilters,
) -> Result<Vec<PublicSummaryRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST_OPEN))
        .bind(organization_id.as_uuid())
        .bind(after.map(|cursor| micros(cursor.created_at)))
        .bind(after.map(|cursor| cursor.id.as_uuid()))
        .bind(i64::from(limit))
        .bind(filters.career_site.as_deref())
        .bind(filters.country_code.as_deref())
        .bind(filters.department.as_deref())
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(read_summary).collect()
}

/// A job of the XML feed.
pub struct FeedRow {
    pub summary: PublicSummaryRow,
    pub posting: PostingRow,
    pub organization_slug: String,
    pub description: String,
    pub requirements: Vec<PublicRequirementRow>,
}

/// Up to `limit` open jobs of the transaction's organization, or of the unit with the career
/// site `site`, newest `opened_at` first.
pub async fn feed(
    tx: &mut PublicReadTx,
    site: Option<&str>,
    now: Timestamp,
    limit: u32,
) -> Result<Vec<FeedRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(FEED))
        .bind(organization_id.as_uuid())
        .bind(site)
        .bind(micros(now))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(FeedRow {
                summary: read_summary(row)?,
                posting: read_posting(row)?,
                organization_slug: row.try_get("organization_slug")?,
                description: row.try_get("description")?,
                requirements: read_requirements(row)?,
            })
        })
        .collect()
}

/// The public name of this organization, provided it still has at least one open job.
pub async fn organization_with_open_jobs(tx: &mut PublicReadTx) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(ORGANIZATION_WITH_OPEN_JOBS))
        .bind(tx.organization_id().as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

/// The organization's name and the facets of the published site `site`, or `None` when the
/// organization has no published site with that slug.
pub async fn published_site_facets(
    tx: &mut PublicReadTx,
    site: &str,
) -> Result<Option<(String, JobFacets)>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(PUBLISHED_SITE_FACETS))
        .bind(organization_id.as_uuid())
        .bind(site)
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok((
            row.try_get("name")?,
            JobFacets {
                countries: row.try_get("countries")?,
                departments: row.try_get("departments")?,
            },
        ))
    })
    .transpose()
}

/// The open job `id` of the transaction's organization, or `None` for a job in any other
/// status, another organization's job, or no job.
pub async fn get_open(tx: &mut PublicReadTx, id: JobId) -> Result<Option<PublicJobRow>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET_OPEN))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(PublicJobRow {
        organization_slug: row.try_get("organization_slug")?,
        logo_url: row.try_get("logo_url")?,
        summary: read_summary(&row)?,
        posting: read_posting(&row)?,
        description: row.try_get("description")?,
        requirements: read_requirements(&row)?,
    }))
}

/// The language of the job `id` when it is closed or filled after it was open.
pub async fn closed_language(
    tx: &mut PublicReadTx,
    id: JobId,
) -> Result<Option<JobLanguage>, DbError> {
    let organization_id = tx.organization_id();
    let language: Option<String> = sqlx::query_scalar(&tenant_sql(CLOSED_LANGUAGE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    language
        .map(|language| JobLanguage::parse(&language).ok_or_else(|| unknown("language")))
        .transpose()
}

/// The name of the transaction's organization.
pub async fn organization_name(tx: &mut PublicReadTx) -> Result<Option<String>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(ORGANIZATION_NAME))
        .bind(organization_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}
