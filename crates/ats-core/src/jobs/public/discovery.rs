//! The reads of one organization's discovery files, each in one [`PublicReadTx`].

use jiff::Timestamp;
use sqlx::PgPool;

use super::{PublicError, PublicJobSummary, PublicRequirement, summary};
use crate::jobs::drafts::ListCursor;
use crate::repo::job_discovery;
use crate::tenancy::PublicReadTx;

/// The most addresses of one organization's sitemap, the limit of the format.
pub const MAX_LISTED: u32 = 50_000;

/// How many jobs one read of [`each_job`] fetches.
const BATCH: u32 = 100;

/// A published career site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSite {
    pub slug: String,
    pub display_name: String,
    pub published_at: Timestamp,
}

/// An open job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedJob {
    pub summary: PublicJobSummary,
    pub updated_at: Timestamp,
}

/// What one organization has in public. It has a site or a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub organization_name: String,
    pub sites: Vec<ListedSite>,
    /// Newest `opened_at` first. With the sites, at most [`MAX_LISTED`].
    pub jobs: Vec<ListedJob>,
}

/// An open job with its texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobText {
    pub summary: PublicJobSummary,
    pub description: String,
    pub requirements: Vec<PublicRequirement>,
}

/// The published sites and open jobs of the organization with `slug`. `NotFound` for an unknown
/// slug and for an organization with neither.
pub async fn listing(pool: &PgPool, slug: &str) -> Result<Listing, PublicError> {
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let sites = job_discovery::sites(&mut tx).await?;
    let room = MAX_LISTED.saturating_sub(u32::try_from(sites.len()).unwrap_or(u32::MAX));
    let jobs = job_discovery::open_jobs(&mut tx, room).await?;
    tx.commit().await?;
    let organization_name = sites
        .first()
        .map(|site| site.organization_name.clone())
        .or_else(|| jobs.first().map(|(job, _)| job.organization_name.clone()))
        .ok_or(PublicError::NotFound)?;
    Ok(Listing {
        organization_name,
        sites: sites
            .into_iter()
            .map(|site| ListedSite {
                slug: site.career_site_slug,
                display_name: site.display_name,
                published_at: site.published_at,
            })
            .collect(),
        jobs: jobs
            .into_iter()
            .map(|(row, updated_at)| ListedJob {
                summary: summary(row),
                updated_at,
            })
            .collect(),
    })
}

/// Gives `take` the open jobs of the organization with `slug`, newest first, until it answers
/// `false`, and returns the organization's name. `NotFound` as for [`listing`].
pub async fn each_job(
    pool: &PgPool,
    slug: &str,
    mut take: impl FnMut(JobText) -> bool,
) -> Result<String, PublicError> {
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let mut name = job_discovery::sites(&mut tx)
        .await?
        .into_iter()
        .next()
        .map(|site| site.organization_name);
    let mut after = None;
    'jobs: loop {
        let rows = job_discovery::open_job_texts(&mut tx, after, BATCH).await?;
        let full = rows.len() == BATCH as usize;
        for row in rows {
            name.get_or_insert_with(|| row.summary.organization_name.clone());
            after = Some(ListCursor {
                created_at: row.summary.opened_at,
                id: row.summary.id,
            });
            let job = JobText {
                summary: summary(row.summary),
                description: row.description,
                requirements: row
                    .requirements
                    .into_iter()
                    .map(|r| PublicRequirement {
                        name: r.name,
                        description: r.description,
                        must_have: r.must_have,
                    })
                    .collect(),
            };
            if !take(job) {
                break 'jobs;
            }
        }
        if !full {
            break;
        }
    }
    tx.commit().await?;
    name.ok_or(PublicError::NotFound)
}
