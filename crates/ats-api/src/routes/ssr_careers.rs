//! The HTML of `/careers/` (ADR 0025): pages for people and search engines, outside `/v1` and
//! the OpenAPI document. `GET` and `HEAD`, the same bytes for everybody.
//!
//! An address under `/careers/` can hold a token. No path segment and no query value is logged
//! or written into a page that is not one of the rendered ones.

use std::sync::Arc;

use ats_core::career_site::public as sites_public;
use ats_core::ids::JobId;
use ats_core::jobs::JobLanguage;
use ats_core::jobs::public::{
    self as jobs_public, JobFilters, Page as JobsPage, PublicError, PublicJob,
};
use ats_core::public_pages::pages::{self, Page};
use ats_core::public_pages::shell::Shell;
use axum::Router;
use axum::extract::State;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY, VARY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use uuid::Uuid;

use crate::app::AppState;
use crate::error::{ApiError, FixedInstance, PageResponse};
use crate::routes::ssr_discovery::{self, OrganizationFile};

const ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/careers", get(careers))
        .route("/careers/", get(careers))
        .route("/careers/{*path}", get(careers))
        .merge(ssr_discovery::root_routes())
}

/// What an address under `/careers` asks for.
#[derive(Debug, PartialEq, Eq)]
enum Address<'a> {
    Organization(&'a str),
    File(&'a str, OrganizationFile),
    Site(&'a str, &'a str),
    Job(&'a str, &'a str),
    /// The Markdown page of a job, `{jobId}.md`.
    JobMarkdown(&'a str, &'a str),
    /// A page of the web app, such as the application form.
    Application,
}

/// The segments are taken as they are written: slugs and job IDs need no percent encoding.
fn address(path: &str) -> Address<'_> {
    let path = path.strip_prefix("/careers").unwrap_or_default();
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    match segments[..] {
        [organization] if !organization.is_empty() => Address::Organization(organization),
        [organization, "sitemap.xml"] => Address::File(organization, OrganizationFile::Sitemap),
        [organization, "llms.txt"] => Address::File(organization, OrganizationFile::Llms),
        [organization, "llms-full.txt"] => Address::File(organization, OrganizationFile::LlmsFull),
        [organization, site] if site != "jobs" => Address::Site(organization, site),
        [organization, "jobs", job] => match job.strip_suffix(".md") {
            Some(job) => Address::JobMarkdown(organization, job),
            None => Address::Job(organization, job),
        },
        _ => Address::Application,
    }
}

async fn careers(State(state): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    let shell = match &state.careers_shell {
        Some(file) => Some(file.current().await),
        None => None,
    };
    let address = address(uri.path());
    // The job's address answers in the form that is asked for.
    let negotiated = matches!(address, Address::Job(..) | Address::JobMarkdown(..));
    let found = match address {
        Address::Application => return application(shell),
        Address::File(organization, file) => {
            return ssr_discovery::organization_file(&state, organization, file)
                .await
                .unwrap_or_else(|| not_found(shell));
        }
        Address::Organization(organization) => organization_page(&state, organization).await,
        Address::Site(organization, site) => site_page(&state, organization, site).await,
        Address::Job(organization, job) if !ssr_discovery::prefers_markdown(&headers) => {
            job_page(&state, organization, job).await
        }
        Address::Job(organization, job) | Address::JobMarkdown(organization, job) => {
            ssr_discovery::job_markdown(&state, organization, job).await
        }
    };
    let mut response = match found {
        Ok(Found::Page(found)) => {
            let shell = shell.unwrap_or_else(|| Arc::new(Shell::plain()));
            let body = shell.render(&found.head, &found.content);
            page(StatusCode::OK, &shell, body)
        }
        // A page without scripts, whatever the web app's shell is.
        Ok(Found::Closed(closed)) => {
            let plain = Shell::plain();
            let body = plain.render(&closed.head, &closed.content);
            page(StatusCode::GONE, &plain, body)
        }
        Ok(Found::Markdown(status, body)) => ssr_discovery::markdown_page(status, body),
        Ok(Found::Nothing) => not_found(shell),
        Err(error) => {
            let mut response = ApiError::from(error).into_response();
            // The address is not repeated.
            response.extensions_mut().insert(FixedInstance("/careers"));
            set(&mut response, CACHE_CONTROL, "no-store");
            response
        }
    };
    // A `404` has it already.
    if negotiated && response.status() != StatusCode::NOT_FOUND {
        response
            .headers_mut()
            .append(VARY, HeaderValue::from_static("accept"));
    }
    response
}

/// What a rendered address leads to.
pub(super) enum Found {
    Page(Page),
    Closed(Page),
    /// The Markdown page of a job, with its status.
    Markdown(StatusCode, String),
    Nothing,
}

/// `None` for the reads' one answer for nothing to show.
fn shown<T>(read: Result<T, PublicError>) -> Result<Option<T>, ats_core::db::DbError> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(PublicError::NotFound) => Ok(None),
        Err(PublicError::Db(error)) => Err(error),
    }
}

/// What the address of a job leads to, for both of its forms.
pub(super) enum Job {
    Open(Box<PublicJob>),
    /// The job was public and has closed. `linked` says whether the organization still has
    /// something public to link to.
    Closed {
        language: JobLanguage,
        linked: bool,
    },
    Nothing,
}

/// The one lookup behind the `200`, `410` and `404` of a job (ADR 0025 §4).
pub(super) async fn job(
    state: &AppState,
    organization: &str,
    job: &str,
) -> Result<Job, ats_core::db::DbError> {
    let Ok(job) = Uuid::parse_str(job) else {
        return Ok(Job::Nothing);
    };
    let job = JobId::from_uuid(job);
    let open =
        shown(jobs_public::get_open(&state.pool, &state.digest_keys, organization, job).await)?;
    if let Some(open) = open {
        return Ok(Job::Open(Box::new(open)));
    }
    let Some(language) = jobs_public::closed_language(&state.pool, organization, job).await? else {
        return Ok(Job::Nothing);
    };
    let linked = shown(sites_public::list_sites(&state.pool, organization).await)?.is_some()
        || open_jobs(state, organization, JobFilters::default())
            .await?
            .is_some();
    Ok(Job::Closed { language, linked })
}

async fn job_page(
    state: &AppState,
    organization: &str,
    id: &str,
) -> Result<Found, ats_core::db::DbError> {
    let origin = state.auth.public_origin.as_deref();
    Ok(match job(state, organization, id).await? {
        Job::Open(open) => Found::Page(pages::job_page(&open, origin)),
        Job::Closed { language, linked } => {
            Found::Closed(pages::closed_page(language, linked.then_some(organization)))
        }
        Job::Nothing => Found::Nothing,
    })
}

async fn open_jobs(
    state: &AppState,
    organization: &str,
    filters: JobFilters,
) -> Result<Option<jobs_public::PublicJobList>, ats_core::db::DbError> {
    let page = JobsPage {
        after: None,
        limit: jobs_public::MAX_PAGE,
    };
    shown(jobs_public::list_open(&state.pool, organization, page, &filters).await)
}

async fn site_page(
    state: &AppState,
    organization: &str,
    site: &str,
) -> Result<Found, ats_core::db::DbError> {
    let Some(published) = shown(sites_public::get_site(&state.pool, organization, site).await)?
    else {
        return Ok(Found::Nothing);
    };
    let filters = JobFilters {
        career_site: Some(published.career_site_slug.clone()),
        ..JobFilters::default()
    };
    let jobs = open_jobs(state, organization, filters)
        .await?
        .map(|list| list.items)
        .unwrap_or_default();
    Ok(Found::Page(pages::site_page(
        organization,
        &published,
        &jobs,
        state.auth.public_origin.as_deref(),
    )))
}

async fn organization_page(
    state: &AppState,
    organization: &str,
) -> Result<Found, ats_core::db::DbError> {
    let sites =
        shown(sites_public::list_sites(&state.pool, organization).await)?.unwrap_or_default();
    let jobs = open_jobs(state, organization, JobFilters::default()).await?;
    let (name, jobs) = match jobs {
        Some(list) => (Some(list.organization_name), list.items),
        None if sites.is_empty() => return Ok(Found::Nothing),
        None => (
            jobs_public::organization_name(&state.pool, organization).await?,
            Vec::new(),
        ),
    };
    let Some(name) = name else {
        return Ok(Found::Nothing);
    };
    // An organization has no language of its own: its newest job's, else its first site's.
    let language = match (jobs.first(), sites.first()) {
        (Some(job), _) => job.language,
        (None, Some(site)) => {
            shown(sites_public::get_site(&state.pool, organization, &site.career_site_slug).await)?
                .map_or(JobLanguage::EnUs, |site| site.language)
        }
        (None, None) => JobLanguage::EnUs,
    };
    let sites: Vec<(String, String)> = sites
        .into_iter()
        .map(|site| (site.career_site_slug, site.display_name))
        .collect();
    Ok(Found::Page(pages::organization_page(
        organization,
        &name,
        language,
        &sites,
        &jobs,
        state.auth.public_origin.as_deref(),
    )))
}

/// A page of the web app: the shell as it is, never indexed or stored.
fn application(shell: Option<Arc<Shell>>) -> Response {
    let mut response = match shell {
        Some(shell) => page(StatusCode::OK, &shell, shell.original().to_owned()),
        None => {
            let plain = Shell::plain();
            let body = plain.original().to_owned();
            page(StatusCode::SERVICE_UNAVAILABLE, &plain, body)
        }
    };
    set(&mut response, CACHE_CONTROL, "no-store");
    set(&mut response, ROBOTS_TAG, "noindex");
    response
}

/// The one answer for an address with nothing to show: the same bytes whatever was asked.
fn not_found(shell: Option<Arc<Shell>>) -> Response {
    let shell = shell.unwrap_or_else(|| Arc::new(Shell::plain()));
    let mut response = page(StatusCode::NOT_FOUND, &shell, shell.original().to_owned());
    set(&mut response, ROBOTS_TAG, "noindex");
    // A job's address answers in the form that is asked for, and every `404` is the same.
    set(&mut response, VARY, "accept");
    response
}

fn set(response: &mut Response, name: HeaderName, value: &'static str) {
    response
        .headers_mut()
        .insert(name, HeaderValue::from_static(value));
}

/// An HTML answer with the security headers (ADR 0025 §6) and `Cache-Control: no-cache`.
fn page(status: StatusCode, shell: &Shell, body: String) -> Response {
    let mut response = (status, body).into_response();
    let hashes = shell.script_hashes().join(" ");
    let policy = format!(
        "default-src 'self'; script-src 'self' {hashes}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' https: data: blob:; media-src 'self' blob:; font-src 'self'; \
         connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; \
         frame-ancestors 'self'"
    );
    if let Ok(policy) = HeaderValue::from_str(&policy) {
        response
            .headers_mut()
            .insert(CONTENT_SECURITY_POLICY, policy);
    }
    set(&mut response, CONTENT_TYPE, "text/html; charset=utf-8");
    set(&mut response, CACHE_CONTROL, "no-cache");
    set(&mut response, X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(
        &mut response,
        REFERRER_POLICY,
        "strict-origin-when-cross-origin",
    );
    response.extensions_mut().insert(PageResponse);
    response
}
