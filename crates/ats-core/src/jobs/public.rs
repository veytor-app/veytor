//! Public job reads (job requisitions spec §7.6; ADR 0005 §2): one function per operation, each
//! in a read-only transaction scoped to the organization of the slug.
//!
//! The handler never holds a transaction. Each function resolves the slug to an organization ID
//! through the named system-scope lookup [`crate::organizations::public_id_by_slug`], which
//! returns the ID only, then reads under row-level security in a
//! [`PublicReadTx`](crate::tenancy::PublicReadTx), which only this module's functions accept.
//! Every read selects only the public columns of `open` jobs.
//!
//! Missing organizations and jobs use the same [`PublicError::NotFound`]: an unknown slug, another
//! organization's job ID, a job in any status but `open`, and an organization with no open job.

use sqlx::PgPool;
use uuid::Uuid;

/// What the sitemaps and llms files list.
pub mod discovery;

use crate::candidates::identity::DigestKeys;
use crate::country_packs::CountryPackRegistry;
use crate::db::DbError;
use crate::ids::JobId;
use crate::jobs::drafts::ListCursor;
use crate::jobs::{JobLanguage, SalaryPeriod, WorkplaceType};
use crate::repo::job_public::{self, PublicJobRow, PublicRequirementRow, PublicSummaryRow};
pub use crate::repo::job_public::{JobFacets, JobFilters};
use crate::tenancy::PublicReadTx;

/// The largest page of the public list.
pub const MAX_PAGE: u32 = 100;
/// The page the public list returns when none is asked for.
pub const DEFAULT_PAGE: u32 = 50;

/// Why a public read found nothing to show.
#[derive(Debug, thiserror::Error)]
pub enum PublicError {
    /// The one answer for every case of nothing to show.
    #[error("not found")]
    NotFound,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// A page request: where to start, and how many (at most [`MAX_PAGE`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    /// The cursor a previous page returned.
    pub after: Option<ListCursor>,
    pub limit: u32,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            after: None,
            limit: DEFAULT_PAGE,
        }
    }
}

/// A contract type as the public sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicContractType {
    pub id: String,
    /// The `en-US` label of the job's pack.
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicLocation {
    pub country_code: String,
    pub subdivision_code: Option<String>,
    pub city: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicSalary {
    pub min_minor_units: i64,
    pub max_minor_units: i64,
    pub currency: String,
    pub period: SalaryPeriod,
}

/// A job in the public list (spec §7.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicJobSummary {
    pub id: JobId,
    pub title: String,
    pub language: JobLanguage,
    /// The unit's public display name, else the organization's name.
    pub business_unit_display_name: String,
    pub location: PublicLocation,
    pub workplace_type: WorkplaceType,
    pub contract_type: Option<PublicContractType>,
    pub salary: Option<PublicSalary>,
    pub department: Option<String>,
    /// The unit's slug when its career site is published.
    pub career_site_slug: Option<String>,
    pub opened_at: jiff::Timestamp,
}

/// One criterion as the public sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRequirement {
    pub name: String,
    pub description: String,
    pub must_have: bool,
}

/// A job's public page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicJob {
    /// The `form_revision` of the application form, so the page and the form agree.
    pub form_revision: String,
    pub summary: PublicJobSummary,
    pub organization_slug: String,
    /// The logo of the unit's published career site.
    pub logo_url: Option<String>,
    pub postal_code: Option<String>,
    /// Until when the posting is offered to search engines.
    pub valid_through: Option<jiff::Timestamp>,
    /// The unit's website.
    pub website_url: Option<String>,
    pub description: String,
    pub requirements: Vec<PublicRequirement>,
}

/// A page of the public list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicJobList {
    pub organization_name: String,
    pub items: Vec<PublicJobSummary>,
    pub next_cursor: Option<ListCursor>,
    /// Present when the list is filtered to one career site.
    pub facets: Option<JobFacets>,
}

fn summary(row: PublicSummaryRow) -> PublicJobSummary {
    let contract_type = row.contract_type.map(|id| {
        let label = CountryPackRegistry::contract_types(row.country)
            .iter()
            .find(|kind| kind.id == id)
            .map_or_else(|| id.clone(), |kind| kind.label.to_owned());
        PublicContractType { id, label }
    });
    PublicJobSummary {
        id: row.id,
        title: row.title,
        language: row.language,
        business_unit_display_name: row.display_name,
        location: PublicLocation {
            country_code: row.country.as_str().to_owned(),
            subdivision_code: row.subdivision,
            city: row.city,
        },
        workplace_type: row.workplace_type,
        contract_type,
        salary: row.salary.map(|salary| PublicSalary {
            min_minor_units: salary.min_minor_units,
            max_minor_units: salary.max_minor_units,
            currency: row.currency,
            period: salary.period,
        }),
        department: row.department,
        career_site_slug: row.career_site_slug,
        opened_at: row.opened_at,
    }
}

fn requirement(row: PublicRequirementRow) -> PublicRequirement {
    PublicRequirement {
        name: row.name,
        description: row.description,
        must_have: row.must_have,
    }
}

/// The open jobs of the organization with `slug`, newest `opened_at` first, one page.
/// `NotFound` for an unknown slug, for an organization with no open job, and for a career site
/// filter that names no published site of it. A filter or a cursor that leaves nothing returns
/// an empty terminal page.
pub async fn list_open(
    pool: &PgPool,
    slug: &str,
    page: Page,
    filters: &JobFilters,
) -> Result<PublicJobList, PublicError> {
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    if filters
        .career_site
        .as_deref()
        .is_some_and(|site| !crate::career_site::revisions::is_valid_slug(site))
    {
        return Err(PublicError::NotFound);
    }
    let limit = page.limit.clamp(1, MAX_PAGE);
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    // One more than the page, to know whether another page follows.
    let site = match &filters.career_site {
        Some(site) => Some(
            job_public::published_site_facets(&mut tx, site)
                .await?
                .ok_or(PublicError::NotFound)?,
        ),
        None => None,
    };
    let mut rows = job_public::list_open(&mut tx, page.after, limit + 1, filters).await?;
    let filtered = page.after.is_some() || *filters != JobFilters::default();
    let (organization_name, facets) = match site {
        Some((name, facets)) => (Some(name), Some(facets)),
        None => {
            let name = match rows.first() {
                Some(row) => Some(row.organization_name.clone()),
                None if filtered => job_public::organization_with_open_jobs(&mut tx).await?,
                None => None,
            };
            (name, None)
        }
    };
    tx.commit().await?;
    let organization_name = organization_name.ok_or(PublicError::NotFound)?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = more.then(|| {
        let last = rows
            .last()
            .expect("a page that has a successor is not empty");
        ListCursor {
            created_at: last.opened_at,
            id: last.id,
        }
    });
    Ok(PublicJobList {
        organization_name,
        items: rows.into_iter().map(summary).collect(),
        next_cursor,
        facets,
    })
}

/// The most jobs one XML feed holds.
pub const MAX_FEED_JOBS: u32 = 5_000;

/// What the XML feed of an organization shows.
pub struct Feed {
    pub organization_name: String,
    pub organization_slug: String,
    /// Newest `opened_at` first. The feed shows no logo and no form.
    pub jobs: Vec<PublicJob>,
}

/// The open jobs of the organization with `slug`, or of the unit with the published career site
/// `site`, that are still [offered](crate::jobs::distribution::is_offered) at `now`. `NotFound` for an unknown slug, for an organization with no open job, and for a `site`
/// that names no published site of it.
pub async fn feed(
    pool: &PgPool,
    slug: &str,
    site: Option<&str>,
    now: jiff::Timestamp,
) -> Result<Feed, PublicError> {
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    if site.is_some_and(|site| !crate::career_site::revisions::is_valid_slug(site)) {
        return Err(PublicError::NotFound);
    }
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let name = job_public::organization_with_open_jobs(&mut tx)
        .await?
        .ok_or(PublicError::NotFound)?;
    if let Some(site) = site {
        job_public::published_site_facets(&mut tx, site)
            .await?
            .ok_or(PublicError::NotFound)?;
    }
    let rows = job_public::feed(&mut tx, site, now, MAX_FEED_JOBS).await?;
    tx.commit().await?;
    Ok(Feed {
        organization_name: name,
        organization_slug: rows
            .first()
            .map_or_else(|| slug.to_owned(), |row| row.organization_slug.clone()),
        jobs: rows
            .into_iter()
            .map(|row| PublicJob {
                organization_slug: row.organization_slug,
                summary: summary(row.summary),
                description: row.description,
                logo_url: None,
                postal_code: row.posting.postal_code,
                valid_through: row.posting.valid_through,
                website_url: row.posting.website_url,
                requirements: row.requirements.into_iter().map(requirement).collect(),
                form_revision: String::new(),
            })
            .collect(),
    })
}

/// The open job `id` of the organization with `slug`. `NotFound` for every other case.
pub async fn get_open(
    pool: &PgPool,
    keys: &DigestKeys,
    slug: &str,
    id: JobId,
) -> Result<PublicJob, PublicError> {
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let row: Option<PublicJobRow> = job_public::get_open(&mut tx, id).await?;
    let form = job_public::get_form(&mut tx, id).await?;
    tx.commit().await?;
    let (Some(row), Some(form)) = (row, form) else {
        return Err(PublicError::NotFound);
    };
    Ok(PublicJob {
        organization_slug: row.organization_slug,
        logo_url: row.logo_url,
        postal_code: row.posting.postal_code,
        valid_through: row.posting.valid_through,
        website_url: row.posting.website_url,
        form_revision: keys.form_revision(organization_id, &form.knockout_questions),
        description: row.description,
        requirements: row.requirements.into_iter().map(requirement).collect(),
        summary: summary(row.summary),
    })
}

/// The language of the job `id` of the organization with `slug`, when it was public and is now
/// `closed` or `filled` in a unit that is not archived (ADR 0025 §4). Nothing else of a job that
/// is not open is read. `None` for every other case.
pub async fn closed_language(
    pool: &PgPool,
    slug: &str,
    id: JobId,
) -> Result<Option<JobLanguage>, DbError> {
    let Some(organization_id) = crate::organizations::public_id_by_slug(pool, slug).await? else {
        return Ok(None);
    };
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let language = job_public::closed_language(&mut tx, id).await?;
    tx.commit().await?;
    Ok(language)
}

/// What the public address of one job leads to, whatever format it is asked in.
#[derive(Debug)]
pub enum JobLookup {
    /// Answered with 200.
    Open(Box<PublicJob>),
    /// Answered with 410: the job was public and is now closed or filled.
    Closed {
        language: JobLanguage,
        /// The organization still has an open job or a published career site to link to.
        has_open_pages: bool,
    },
    /// Answered with 404, the same for a malformed ID and every job that is not shown.
    NotFound,
}

/// Looks up the job that the address segment `id` names for the organization with `slug`.
pub async fn lookup(
    pool: &PgPool,
    keys: &DigestKeys,
    slug: &str,
    id: &str,
) -> Result<JobLookup, DbError> {
    let Ok(id) = Uuid::parse_str(id).map(JobId::from_uuid) else {
        return Ok(JobLookup::NotFound);
    };
    match get_open(pool, keys, slug, id).await {
        Ok(job) => return Ok(JobLookup::Open(Box::new(job))),
        Err(PublicError::NotFound) => {}
        Err(PublicError::Db(error)) => return Err(error),
    }
    let Some(language) = closed_language(pool, slug, id).await? else {
        return Ok(JobLookup::NotFound);
    };
    // The list answers `NotFound` when the organization has no published site.
    let has_sites = match crate::career_site::public::list_sites(pool, slug).await {
        Ok(_) => true,
        Err(PublicError::NotFound) => false,
        Err(PublicError::Db(error)) => return Err(error),
    };
    let has_open_pages = has_sites || {
        let first = Page {
            after: None,
            limit: 1,
        };
        match list_open(pool, slug, first, &JobFilters::default()).await {
            Ok(_) => true,
            Err(PublicError::NotFound) => false,
            Err(PublicError::Db(error)) => return Err(error),
        }
    };
    Ok(JobLookup::Closed {
        language,
        has_open_pages,
    })
}

/// The public name of the organization with `slug`. A caller shows it only when the
/// organization has something public.
pub async fn organization_name(pool: &PgPool, slug: &str) -> Result<Option<String>, DbError> {
    let Some(organization_id) = crate::organizations::public_id_by_slug(pool, slug).await? else {
        return Ok(None);
    };
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let name = job_public::organization_name(&mut tx).await?;
    tx.commit().await?;
    Ok(name)
}
