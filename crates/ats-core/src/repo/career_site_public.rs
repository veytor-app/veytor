//! The public reads of published career sites (career site spec §7.2), in a [`PublicReadTx`].
//! Only published revisions are joined; drafts and prompt history are never read.

use sqlx::Row;

use crate::db::DbError;
use crate::repo::{record_query, tenant_sql};
use crate::tenancy::PublicReadTx;

const LIST_PUBLISHED: &str = "\
SELECT b.career_site_slug,
       coalesce(nullif(b.branding_config ->> 'display_name', ''), o.name) AS display_name
FROM career_site_revisions r
JOIN business_units b ON b.organization_id = r.organization_id AND b.id = r.business_unit_id
JOIN organizations o ON o.id = r.organization_id
WHERE /*tenant*/r.organization_id = $1 AND r.status = 'published'
  AND b.career_site_slug IS NOT NULL
ORDER BY display_name, b.career_site_slug";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 1] = [LIST_PUBLISHED];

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
