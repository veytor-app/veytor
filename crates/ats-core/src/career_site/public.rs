//! Public career site reads (career site spec §7.2). As in [`crate::jobs::public`], the slug
//! resolves to an organization ID and the read runs under row-level security in a
//! [`PublicReadTx`](crate::tenancy::PublicReadTx).

use sqlx::PgPool;

use crate::jobs::public::PublicError;
use crate::repo::career_site_public::{self, PublicSiteRow};
use crate::tenancy::PublicReadTx;

/// The published sites of the organization with `slug`. `NotFound` for an unknown slug and for
/// an organization with no published site.
pub async fn list_sites(pool: &PgPool, slug: &str) -> Result<Vec<PublicSiteRow>, PublicError> {
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let sites = career_site_public::list_published(&mut tx).await?;
    tx.commit().await?;
    if sites.is_empty() {
        return Err(PublicError::NotFound);
    }
    Ok(sites)
}
