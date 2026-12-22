//! Named system-scope lookups on organizations (ADR 0003 §1).

use sqlx::{PgPool, Row};

use crate::db::DbError;
use crate::ids::OrganizationId;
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
