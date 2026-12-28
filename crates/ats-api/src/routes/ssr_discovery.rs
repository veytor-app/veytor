//! The discovery files (ADR 0025 §1, §8, §9): `robots.txt`, the sitemaps and the llms files,
//! outside `/v1` and the OpenAPI document. Without `PUBLIC_ORIGIN` there are no absolute
//! addresses, so every file but `robots.txt` is not there.

use std::sync::Arc;
use std::time::Duration;

use ats_core::jobs::public::PublicError;
use ats_core::jobs::public::discovery as reads;
use ats_core::organizations::{self, PublicOrganization};
use ats_core::public_pages::discovery::{self, FullText, MAX_FULL_TEXT};
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::app::AppState;
use crate::error::{ApiError, PageResponse};

const TEXT: &str = "text/plain; charset=utf-8";
const XML: &str = "application/xml; charset=utf-8";
const MARKDOWN: &str = "text/markdown; charset=utf-8";

/// How long the organizations of the root files are kept (ADR 0025 §8).
const DIRECTORY_AGE: Duration = Duration::from_secs(60);

type Organizations = Arc<Vec<PublicOrganization>>;

/// The organizations of the root files, as last read. The lock is held while they are read, so
/// one request at a time reads them.
#[derive(Clone, Default)]
struct Directory(Arc<Mutex<Option<(Instant, Organizations)>>>);

impl Directory {
    async fn organizations(&self, state: &AppState) -> Result<Organizations, ApiError> {
        let mut kept = self.0.lock().await;
        if let Some((read_at, organizations)) = kept.as_ref()
            && read_at.elapsed() < DIRECTORY_AGE
        {
            return Ok(organizations.clone());
        }
        let organizations = Arc::new(organizations::public_directory(&state.pool).await?);
        *kept = Some((Instant::now(), organizations.clone()));
        Ok(organizations)
    }
}

pub(crate) fn root_routes() -> Router<AppState> {
    Router::new()
        .route("/robots.txt", get(robots))
        .route("/sitemap.xml", get(sitemap))
        .route("/llms.txt", get(llms))
        .route("/llms-full.txt", get(llms_full))
        .layer(Extension(Directory::default()))
}

async fn robots(State(state): State<AppState>) -> Response {
    let origin = state.auth.public_origin.as_deref();
    file(TEXT, discovery::robots_txt(origin))
}

async fn sitemap(state: State<AppState>, directory: Extension<Directory>) -> Response {
    root(state, directory, XML, discovery::sitemap_index).await
}

async fn llms(state: State<AppState>, directory: Extension<Directory>) -> Response {
    root(state, directory, MARKDOWN, discovery::llms).await
}

async fn llms_full(state: State<AppState>, directory: Extension<Directory>) -> Response {
    root(state, directory, MARKDOWN, discovery::llms_full).await
}

/// A root file over every organization.
async fn root(
    State(state): State<AppState>,
    Extension(directory): Extension<Directory>,
    content_type: &'static str,
    build: fn(&str, &[PublicOrganization]) -> String,
) -> Response {
    let Some(origin) = state.auth.public_origin.as_deref() else {
        let mut response = StatusCode::NOT_FOUND.into_response();
        response.extensions_mut().insert(PageResponse);
        return response;
    };
    match directory.organizations(&state).await {
        Ok(organizations) => file(content_type, build(origin, &organizations)),
        Err(err) => err.into_response(),
    }
}

/// A file of one organization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrganizationFile {
    Sitemap,
    Llms,
    LlmsFull,
}

/// The answer for a file of the organization with `slug`, or `None` when there is none: the
/// slug is unknown, the organization has nothing public, or there is no public origin.
pub(crate) async fn organization_file(
    state: &AppState,
    slug: &str,
    which: OrganizationFile,
) -> Option<Response> {
    let origin = state.auth.public_origin.as_deref()?;
    let built = match which {
        OrganizationFile::Sitemap => reads::listing(&state.pool, slug)
            .await
            .map(|listing| file(XML, discovery::organization_sitemap(origin, slug, &listing))),
        OrganizationFile::Llms => reads::listing(&state.pool, slug).await.map(|listing| {
            file(
                MARKDOWN,
                discovery::organization_llms(origin, slug, &listing),
            )
        }),
        OrganizationFile::LlmsFull => {
            let mut full = FullText::new(origin, slug, MAX_FULL_TEXT);
            reads::each_job(&state.pool, slug, |job| full.push(&job))
                .await
                .map(|name| file(MARKDOWN, full.finish(&name)))
        }
    };
    match built {
        Ok(response) => Some(response),
        Err(PublicError::NotFound) => None,
        Err(PublicError::Db(err)) => Some(ApiError::from(err).into_response()),
    }
}

/// A file that caches may keep for five minutes (ADR 0025 §7).
fn file(content_type: &'static str, body: String) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}
