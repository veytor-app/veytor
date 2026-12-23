//! Public career site reads (career site spec §7.2). As in [`crate::jobs::public`], the slug
//! resolves to an organization ID and the read runs under row-level security in a
//! [`PublicReadTx`](crate::tenancy::PublicReadTx).

use jiff::Timestamp;
use sqlx::PgPool;

use super::document::CareerSiteDocument;
use crate::db::DbError;
use crate::jobs::JobLanguage;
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

/// A published site.
pub struct PublicSite {
    pub career_site_slug: String,
    pub display_name: String,
    pub language: JobLanguage,
    pub document: CareerSiteDocument,
    pub published_at: Timestamp,
}

#[derive(Debug, thiserror::Error)]
#[error("a published career site holds a value this build does not know")]
struct UnknownValue;

/// The published revision of one site. `NotFound` for every other case (spec §4).
pub async fn get_site(
    pool: &PgPool,
    slug: &str,
    site_slug: &str,
) -> Result<PublicSite, PublicError> {
    // No stored slug is anything else, and PostgreSQL refuses a NUL.
    if !super::revisions::is_valid_slug(site_slug) {
        return Err(PublicError::NotFound);
    }
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let row = career_site_public::get_published(&mut tx, site_slug).await?;
    tx.commit().await?;
    let row = row.ok_or(PublicError::NotFound)?;
    let unknown = || DbError::Query(Box::new(UnknownValue));
    Ok(PublicSite {
        career_site_slug: row.career_site_slug,
        display_name: row.display_name,
        language: JobLanguage::parse(&row.language).ok_or_else(unknown)?,
        document: serde_json::from_str(&row.document).map_err(|_| unknown())?,
        published_at: row.published_at,
    })
}
