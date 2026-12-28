//! What the sitemaps and llms files of one organization list (Career Builder v2 spec §8.3, §9),
//! read in a [`PublicReadTx`] with the same visibility as [`super::job_public`].

use jiff::Timestamp;
use sqlx::Row;
use sqlx::types::Json;

use super::job_public::{PublicRequirementRow, PublicSummaryRow, read_summary, summary_columns};
use crate::db::DbError;
use crate::jobs::drafts::ListCursor;
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::PublicReadTx;

const OPEN_JOBS: &str = concat!(
    "SELECT ",
    summary_columns!(),
    ", (extract(epoch FROM j.updated_at) * 1000000)::bigint AS updated_at,
       (extract(epoch FROM j.valid_through) * 1000000)::bigint AS valid_through
FROM jobs j
JOIN business_units b ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
JOIN organizations o ON o.id = j.organization_id
WHERE /*tenant*/j.organization_id = $1 AND j.status = 'open'
  AND b.archived_at IS NULL
ORDER BY j.opened_at DESC, j.id DESC
LIMIT $2"
);

const OPEN_JOB_TEXTS: &str = concat!(
    "SELECT ",
    summary_columns!(),
    ", j.description,
       ARRAY(SELECT jsonb_build_object(
           'name', criterion -> 'name',
           'description', coalesce(criterion -> 'description', '\"\"'::jsonb),
           'must_have', coalesce(criterion -> 'must_have', 'false'::jsonb)
       )
       FROM jsonb_array_elements(j.requirements_json -> 'criteria')
           WITH ORDINALITY AS requirements(criterion, position)
       ORDER BY position) AS requirements
FROM jobs j
JOIN business_units b ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
JOIN organizations o ON o.id = j.organization_id
WHERE /*tenant*/j.organization_id = $1 AND j.status = 'open'
  AND b.archived_at IS NULL
  AND ($2::bigint IS NULL
       OR (j.opened_at, j.id) < (to_timestamp($2::float8 / 1000000), $3::uuid))
ORDER BY j.opened_at DESC, j.id DESC
LIMIT $4"
);

const SITES: &str = "\
SELECT o.name AS organization_name, b.career_site_slug,
       coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name,
       (extract(epoch FROM r.published_at) * 1000000)::bigint AS published_at
FROM career_site_revisions r
JOIN business_units b ON b.organization_id = r.organization_id AND b.id = r.business_unit_id
JOIN organizations o ON o.id = r.organization_id
WHERE /*tenant*/r.organization_id = $1 AND r.status = 'published'
  AND b.career_site_slug IS NOT NULL AND b.archived_at IS NULL
ORDER BY display_name, b.career_site_slug";

const UNITS: &str = "\
SELECT coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name,
       b.industry_vertical, b.company_summary
FROM business_units b
JOIN organizations o ON o.id = b.organization_id
WHERE /*tenant*/b.organization_id = $1 AND b.archived_at IS NULL
  AND (b.industry_vertical IS NOT NULL OR b.company_summary IS NOT NULL)
  AND (
      (b.career_site_slug IS NOT NULL AND EXISTS (
          SELECT 1 FROM career_site_revisions r
          WHERE r.organization_id = b.organization_id
            AND r.business_unit_id = b.id AND r.status = 'published'
      ))
      OR EXISTS (
          SELECT 1 FROM jobs j
          WHERE j.organization_id = b.organization_id
            AND j.business_unit_id = b.id AND j.status = 'open'
      )
  )
ORDER BY display_name, b.id";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 4] = [OPEN_JOBS, OPEN_JOB_TEXTS, SITES, UNITS];

/// An open job as the lists name it.
pub struct ListedJobRow {
    pub summary: PublicSummaryRow,
    pub updated_at: Timestamp,
    pub valid_through: Option<Timestamp>,
}

/// Up to `limit` open jobs of the transaction's organization, newest first.
pub async fn open_jobs(tx: &mut PublicReadTx, limit: u32) -> Result<Vec<ListedJobRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(OPEN_JOBS))
        .bind(organization_id.as_uuid())
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(ListedJobRow {
                summary: read_summary(row)?,
                updated_at: from_micros(row.try_get("updated_at")?),
                valid_through: row
                    .try_get::<Option<i64>, _>("valid_through")?
                    .map(from_micros),
            })
        })
        .collect()
}

/// An open job with its texts.
pub struct JobTextRow {
    pub summary: PublicSummaryRow,
    pub description: String,
    pub requirements: Vec<PublicRequirementRow>,
}

/// Up to `limit` open jobs with their texts, newest first, after the job of `after` (a cursor
/// whose `created_at` is that job's `opened_at`).
pub async fn open_job_texts(
    tx: &mut PublicReadTx,
    after: Option<ListCursor>,
    limit: u32,
) -> Result<Vec<JobTextRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(OPEN_JOB_TEXTS))
        .bind(organization_id.as_uuid())
        .bind(after.map(|cursor| micros(cursor.created_at)))
        .bind(after.map(|cursor| cursor.id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            let requirements: Vec<Json<PublicRequirementRow>> = row.try_get("requirements")?;
            Ok(JobTextRow {
                summary: read_summary(row)?,
                description: row.try_get("description")?,
                requirements: requirements.into_iter().map(|item| item.0).collect(),
            })
        })
        .collect()
}

pub struct SiteRow {
    pub organization_name: String,
    pub career_site_slug: String,
    pub display_name: String,
    pub published_at: Timestamp,
}

/// The organization's published sites, by display name.
pub async fn sites(tx: &mut PublicReadTx) -> Result<Vec<SiteRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(SITES))
        .bind(organization_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(SiteRow {
                organization_name: row.try_get("organization_name")?,
                career_site_slug: row.try_get("career_site_slug")?,
                display_name: row.try_get("display_name")?,
                published_at: from_micros(row.try_get("published_at")?),
            })
        })
        .collect()
}

/// A unit with something public that says what it does.
pub struct UnitRow {
    pub display_name: String,
    pub industry_vertical: Option<String>,
    pub company_summary: Option<String>,
}

/// The units with an open job or a published site that have a vertical or a summary.
pub async fn units(tx: &mut PublicReadTx) -> Result<Vec<UnitRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(UNITS))
        .bind(organization_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(UnitRow {
                display_name: row.try_get("display_name")?,
                industry_vertical: row.try_get("industry_vertical")?,
                company_summary: row.try_get("company_summary")?,
            })
        })
        .collect()
}
