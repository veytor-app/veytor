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
    ", (extract(epoch FROM j.updated_at) * 1000000)::bigint AS updated_at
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

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 3] = [OPEN_JOBS, OPEN_JOB_TEXTS, SITES];

/// Up to `limit` open jobs of the transaction's organization, newest first, each with the time
/// it last changed.
pub async fn open_jobs(
    tx: &mut PublicReadTx,
    limit: u32,
) -> Result<Vec<(PublicSummaryRow, Timestamp)>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(OPEN_JOBS))
        .bind(organization_id.as_uuid())
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| Ok((read_summary(row)?, from_micros(row.try_get("updated_at")?))))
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
