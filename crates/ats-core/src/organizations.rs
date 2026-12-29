//! Named system-scope lookups on organizations (ADR 0003 §1).

use jiff::Timestamp;
use sqlx::{PgPool, Row};

use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::repo::from_micros;
use crate::tenancy::SystemTx;

const PUBLIC_ID_BY_SLUG: &str = "SELECT id FROM organizations WHERE slug = $1";

/// System scope: the ID of the organization with `slug`, and nothing else about it. The public
/// job reads use it to scope their read-only transaction (ADR 0005 §2). `None` for an unknown
/// slug.
pub async fn public_id_by_slug(
    pool: &PgPool,
    slug: &str,
) -> Result<Option<OrganizationId>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(PUBLIC_ID_BY_SLUG)
        .bind(slug)
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    row.map(|row| Ok(OrganizationId::from_uuid(row.try_get("id")?)))
        .transpose()
}

/// The most organizations [`public_directory`] returns: the limit of one sitemap index.
pub const MAX_DIRECTORY: u32 = 50_000;

// The newest public change is that of an open job or of a published site, both of a unit that is
// not archived. An organization with neither has no row.
const PUBLIC_DIRECTORY: &str = "
SELECT o.slug, o.name, (extract(epoch FROM max(c.changed_at)) * 1000000)::bigint AS changed_at
FROM organizations o
JOIN (
    SELECT j.organization_id, j.updated_at AS changed_at
    FROM jobs j
    JOIN business_units b
      ON b.organization_id = j.organization_id AND b.id = j.business_unit_id
    WHERE j.status = 'open' AND b.archived_at IS NULL
    UNION ALL
    SELECT r.organization_id, r.published_at
    FROM career_site_revisions r
    JOIN business_units b
      ON b.organization_id = r.organization_id AND b.id = r.business_unit_id
    WHERE r.status = 'published' AND b.archived_at IS NULL AND b.career_site_slug IS NOT NULL
) c ON c.organization_id = o.id
GROUP BY o.id
ORDER BY o.slug
LIMIT $1";

/// An organization that has something public.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicOrganization {
    pub slug: String,
    pub name: String,
    /// The last change of an open job or a published site.
    pub changed_at: Timestamp,
}

/// System scope: every organization with an open job or a published site, by slug, and nothing
/// else about it. Only the root discovery files use it (ADR 0025 §8), because they cover all
/// organizations and row-level security shows a transaction one.
pub async fn public_directory(pool: &PgPool) -> Result<Vec<PublicOrganization>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let rows = sqlx::query(PUBLIC_DIRECTORY)
        .bind(i64::from(MAX_DIRECTORY))
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    rows.iter()
        .map(|row| {
            Ok(PublicOrganization {
                slug: row.try_get("slug")?,
                name: row.try_get("name")?,
                changed_at: from_micros(row.try_get("changed_at")?),
            })
        })
        .collect()
}
