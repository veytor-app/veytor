//! The HTML of `/careers/` (ADR 0025): pages for people and search engines, outside `/v1` and
//! the OpenAPI document. `GET` and `HEAD`, the same bytes for everybody.
//!
//! An address under `/careers/` can hold a token. No path segment and no query value is logged
//! or written into a page that is not one of the rendered ones.

use std::sync::Arc;

use ats_core::public_pages::shell::Shell;
use axum::Router;
use axum::extract::State;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::error::PageResponse;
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
        [organization, "jobs", job] => Address::Job(organization, job),
        _ => Address::Application,
    }
}

async fn careers(State(state): State<AppState>, uri: Uri) -> Response {
    let shell = match &state.careers_shell {
        Some(file) => Some(file.current().await),
        None => None,
    };
    match address(uri.path()) {
        Address::Application => application(shell),
        Address::File(organization, file) => {
            ssr_discovery::organization_file(&state, organization, file)
                .await
                .unwrap_or_else(|| not_found(shell))
        }
        Address::Organization(_) | Address::Site(..) | Address::Job(..) => not_found(shell),
    }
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
