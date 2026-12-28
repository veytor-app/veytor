//! The public reads of published career sites (career site spec §7.2), in a [`PublicReadTx`].
//! Only published revisions of units that are not archived are joined; drafts and prompt
//! history are never read.

use jiff::Timestamp;
use sqlx::Row;

use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::repo::{from_micros, record_query, tenant_sql};
use crate::tenancy::PublicReadTx;

const LIST_PUBLISHED: &str = "\
SELECT b.career_site_slug,
       coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name
FROM career_site_revisions r
JOIN business_units b ON b.organization_id = r.organization_id AND b.id = r.business_unit_id
JOIN organizations o ON o.id = r.organization_id
WHERE /*tenant*/r.organization_id = $1 AND r.status = 'published'
  AND b.career_site_slug IS NOT NULL AND b.archived_at IS NULL
ORDER BY display_name, b.career_site_slug";

const GET_PUBLISHED: &str = "\
SELECT b.career_site_slug,
       coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name,
       r.language, r.career_site_schema_json::text AS document,
       (extract(epoch FROM r.published_at) * 1000000)::bigint AS published_at
FROM career_site_revisions r
JOIN business_units b ON b.organization_id = r.organization_id AND b.id = r.business_unit_id
JOIN organizations o ON o.id = r.organization_id
WHERE /*tenant*/r.organization_id = $1 AND r.status = 'published'
  AND b.career_site_slug = $2 AND b.archived_at IS NULL";

const GET_INTAKE: &str = "\
SELECT b.id AS business_unit_id, r.career_site_schema_json::text AS document,
       b.name AS unit_name, b.country_code AS unit_country_code, b.privacy_contact_email,
       b.retention_days, o.name AS organization_name,
       coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name
FROM career_site_revisions r
JOIN business_units b ON b.organization_id = r.organization_id AND b.id = r.business_unit_id
JOIN organizations o ON o.id = r.organization_id
WHERE /*tenant*/r.organization_id = $1 AND r.status = 'published'
  AND b.career_site_slug = $2 AND b.archived_at IS NULL";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 3] = [LIST_PUBLISHED, GET_PUBLISHED, GET_INTAKE];

/// The published revision of one site with its unit, which controls what the site collects.
pub struct SiteIntakeRow {
    pub business_unit_id: BusinessUnitId,
    pub document: String,
    pub unit_name: String,
    pub unit_country: String,
    pub privacy_contact_email: Option<String>,
    pub retention_days: Option<i32>,
    pub organization_name: String,
    pub display_name: String,
}

pub async fn get_intake(
    tx: &mut PublicReadTx,
    slug: &str,
) -> Result<Option<SiteIntakeRow>, DbError> {
    let organization_id = tx.organization_id();
    record_query(GET_INTAKE);
    let row = sqlx::query(&tenant_sql(GET_INTAKE))
        .bind(organization_id.as_uuid())
        .bind(slug)
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok(SiteIntakeRow {
            business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
            document: row.try_get("document")?,
            unit_name: row.try_get("unit_name")?,
            unit_country: row.try_get("unit_country_code")?,
            privacy_contact_email: row.try_get("privacy_contact_email")?,
            retention_days: row.try_get("retention_days")?,
            organization_name: row.try_get("organization_name")?,
            display_name: row.try_get("display_name")?,
        })
    })
    .transpose()
}

/// The published revision of one site.
pub struct PublicDocumentRow {
    pub career_site_slug: String,
    pub display_name: String,
    pub language: String,
    pub document: String,
    pub published_at: Timestamp,
}

pub async fn get_published(
    tx: &mut PublicReadTx,
    slug: &str,
) -> Result<Option<PublicDocumentRow>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET_PUBLISHED))
        .bind(organization_id.as_uuid())
        .bind(slug)
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok(PublicDocumentRow {
            career_site_slug: row.try_get("career_site_slug")?,
            display_name: row.try_get("display_name")?,
            language: row.try_get("language")?,
            document: row.try_get("document")?,
            published_at: from_micros(row.try_get("published_at")?),
        })
    })
    .transpose()
}

/// A unit with a published site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicSiteRow {
    pub career_site_slug: String,
    pub display_name: String,
}

/// The organization's published sites, by display name.
pub async fn list_published(tx: &mut PublicReadTx) -> Result<Vec<PublicSiteRow>, DbError> {
    let organization_id = tx.organization_id();
    record_query(LIST_PUBLISHED);
    let rows = sqlx::query(&tenant_sql(LIST_PUBLISHED))
        .bind(organization_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(PublicSiteRow {
                career_site_slug: row.try_get("career_site_slug")?,
                display_name: row.try_get("display_name")?,
            })
        })
        .collect()
}
