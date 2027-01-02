//! The `Origin` check (spec §7.1, ADR 0003 §3): the order of checks, steps 1 and 2.
//!
//! Every `POST`, `PUT`, `PATCH`, and `DELETE` whose accepted principal is not a valid API
//! key must carry exactly one `Origin` header equal to `PUBLIC_ORIGIN`; otherwise it gets
//! `403 csrf-rejected` before its handler — and before every authentication error — runs.
//! Only a request a valid key actually authenticates skips the check, and only when all
//! three conditions of §7.1 hold: the matched route accepts a key as its principal, the
//! `Authorization: Bearer` header authenticates a valid key, and the request carries no
//! Veytor cookie. A mere Bearer header, a key that does not authenticate, a valid key on
//! a public route, and a key with a session or portal cookie all still need the `Origin`:
//! principal resolution (step 1) writes nothing, and its outcome only decides whether
//! this exemption applies. A lookup that fails decides nothing: its own error (`503`) is the
//! answer, whatever the `Origin`. The resolved principal is kept in the request's extensions, so
//! the handler's `AuthContext` does not look it up again — and records its use only after
//! this check has passed.
//!
//! Which routes accept a key is the two lists below, by matched path and method. A route
//! in neither list accepts no key (the check fails closed) and the coverage test over the
//! OpenAPI document in this module fails until it is classified: the routed groups are
//! exactly the §7.1 ones — public routes, the routes that set or clear the session
//! cookie, and the privacy portal routes accept no key; every route that authenticates a
//! session or a key does.
//!
//! This covers the public sign-in route, so login CSRF is blocked too. The layer wraps
//! matched routes only and checks only methods a route serves (every route is in the
//! OpenAPI document), so an unknown route is still `404` and a wrong method `405`.
//!
//! A `GET` that writes (the portal export records a request and an audit row) calls
//! [`cross_site_read`] itself, because the session cookie is `SameSite=Lax` and so reaches a
//! top-level `GET` from another site.

use std::collections::HashSet;
use std::sync::OnceLock;

use axum::extract::{MatchedPath, Request, State};
use axum::http::HeaderName;
use axum::http::header::{AUTHORIZATION, ORIGIN};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::auth::{ResolvedBearer, ResolvedMcpBearer, resolve_bearer, resolve_mcp_bearer};
use crate::error::ApiError;

/// Unsafe operations whose route accepts an API key as its principal (§7.1): every route
/// that authenticates a session or a key through `AuthContext`, `BusinessUnitScope`, or
/// `DeferredSession`. `(method, matched path)` pairs, as served.
const KEY_ROUTES: [(&str, &str); 148] = [
    (
        "POST",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/resend",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/share",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/cancel",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/void",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/crm/import-profile",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/prospects/{prospect_id}/dismiss",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences",
    ),
    (
        "PATCH",
        "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/activate",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/archive",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/preview",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/assessment-templates",
    ),
    (
        "PATCH",
        "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
    ),
    (
        "DELETE",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/copilot",
    ),
    (
        "DELETE",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/speakers",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
    ),
    (
        "DELETE",
        "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/spam-clusters/{cluster_id}/review",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/dismiss",
    ),
    ("POST", "/v1/business-units/{business_unit_id}/imports"),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/imports/{import_id}/mapping",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/imports/{import_id}/cancel",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/imports/{import_id}/commit",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/talent-pool/natural-search",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/inbound-email",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/talent-pool/search",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/talent-pool/lookup",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/offers",
    ),
    (
        "PATCH",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/recall",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/reject",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/reopen",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/withdraw",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/send",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/offers/{offer_id}/share",
    ),
    ("PUT", "/v1/privacy/confirmation-emails"),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download",
    ),
    ("POST", "/v1/privacy/application-submission-erasures"),
    ("POST", "/mcp"),
    ("POST", "/v1/me/mcp-keys"),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links",
    ),
    ("DELETE", "/v1/me/mcp-keys/{mcp_key_id}"),
    ("DELETE", "/v1/mcp-keys/{mcp_key_id}"),
    // A key gets `403` from the handlers: only the person's session confirms or cancels.
    ("POST", "/v1/me/gate-proposals/{proposal_id}/confirm"),
    ("DELETE", "/v1/me/gate-proposals/{proposal_id}"),
    ("POST", "/v1/webhook-endpoints"),
    ("PATCH", "/v1/webhook-endpoints/{endpoint_id}"),
    ("DELETE", "/v1/webhook-endpoints/{endpoint_id}"),
    ("POST", "/v1/webhook-endpoints/{endpoint_id}/rotate-secret"),
    ("POST", "/v1/webhook-endpoints/{endpoint_id}/test"),
    (
        "POST",
        "/v1/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver",
    ),
    ("PATCH", "/v1/business-units/{business_unit_id}/career-site"),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/career-site/revisions",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/career-site/revisions/generate",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish",
    ),
    ("POST", "/v1/ai-audit-logs/verify"),
    ("POST", "/v1/compliance-exports"),
    ("POST", "/v1/api-keys"),
    ("DELETE", "/v1/api-keys/{api_key_id}"),
    ("POST", "/v1/business-units"),
    ("PATCH", "/v1/business-units/{business_unit_id}"),
    ("POST", "/v1/business-units/{business_unit_id}/archive"),
    ("POST", "/v1/business-units/{business_unit_id}/candidates"),
    (
        "PATCH",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/phone-enrollment",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/recovery-code",
    ),
    ("POST", "/v1/business-units/{business_unit_id}/jobs"),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages",
    ),
    (
        "PATCH",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage",
    ),
    (
        "PATCH",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings",
    ),
    (
        "PUT",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/close",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/privacy-requests/{id}/identity-check",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-requests",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal",
    ),
    ("PUT", "/v1/privacy/code-channel"),
    ("PUT", "/v1/privacy/code-channel/today"),
    ("POST", "/v1/business-units/{business_unit_id}/unarchive"),
    ("POST", "/v1/invitations"),
    ("DELETE", "/v1/invitations/{invitation_id}"),
    ("POST", "/v1/invitations/{invitation_id}/resend"),
    ("PUT", "/v1/llm-credentials"),
    ("DELETE", "/v1/llm-credentials"),
    ("POST", "/v1/me/password"),
    ("POST", "/v1/messaging/accounts"),
    ("PATCH", "/v1/messaging/accounts/{account_id}"),
    ("POST", "/v1/messaging/accounts/{account_id}/disable"),
    ("PATCH", "/v1/organization"),
    ("PUT", "/v1/sso/oidc"),
    ("DELETE", "/v1/sso/oidc"),
    ("PATCH", "/v1/users/{user_id}"),
    ("POST", "/v1/users/{user_id}/deactivate"),
    ("PUT", "/v1/users/{user_id}/memberships"),
    ("POST", "/v1/users/{user_id}/reactivate"),
    // A key gets `403` from the handler: preferences belong to a person.
    ("PUT", "/v1/me/scheduling-preferences"),
    // A key gets `403` from the handler, as above.
    ("POST", "/v1/me/calendar-connection/authorize"),
    ("DELETE", "/v1/me/calendar-connection"),
    ("DELETE", "/v1/users/{user_id}/calendar-connection"),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/interviewer-pools",
    ),
    (
        "PATCH",
        "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel",
    ),
    (
        "POST",
        "/v1/business-units/{business_unit_id}/interviews/{event_id}/cancel",
    ),
];

/// Unsafe operations whose route accepts no key as its principal (§7.1): the other public
/// routes (they ignore an `Authorization` header), the routes that set or clear the
/// session cookie and invitation acceptance (they refuse one with `401` after this
/// check), and every privacy portal route (a portal request is never authenticated by a
/// key). Their unsafe methods always need the public `Origin`.
const NON_KEY_ROUTES: [(&str, &str); 33] = [
    ("POST", "/v1/assessments/current/start"),
    ("PUT", "/v1/assessments/current/answers/{item_id}"),
    ("POST", "/v1/assessments/current/submit"),
    ("POST", "/v1/webhooks/email/inbound/{adapter}"),
    ("POST", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}"),
    ("POST", "/v1/scheduling/current/book"),
    ("POST", "/v1/scheduling/current/reschedule"),
    ("POST", "/v1/scheduling/current/cancel"),
    ("POST", "/v1/offers/current/accept"),
    ("POST", "/v1/offers/current/decline"),
    (
        "POST",
        "/v1/public/organizations/{organization_slug}/application-codes",
    ),
    (
        "POST",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications",
    ),
    (
        "POST",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
    ),
    ("POST", "/v1/auth/password-reset"),
    ("POST", "/v1/auth/password-reset/confirm"),
    ("POST", "/v1/auth/sessions"),
    ("POST", "/v1/auth/sso/start"),
    ("DELETE", "/v1/auth/sessions/current"),
    ("POST", "/v1/invitations/accept"),
    ("POST", "/v1/invitations/lookup"),
    ("POST", "/v1/portal/application-confirmations"),
    (
        "POST",
        "/v1/portal/application-submissions/{submission_id}/confirmation",
    ),
    ("PUT", "/v1/portal/consents/{purpose}"),
    ("POST", "/v1/portal/codes"),
    ("POST", "/v1/portal/codes/recover"),
    ("POST", "/v1/portal/codes/select"),
    ("POST", "/v1/portal/codes/verify"),
    ("POST", "/v1/portal/erasure"),
    ("POST", "/v1/portal/links"),
    ("POST", "/v1/portal/requests"),
    ("POST", "/v1/portal/requests/{id}/confirm"),
    ("POST", "/v1/portal/sessions"),
    ("DELETE", "/v1/portal/sessions/current"),
];

/// The closed list of public unsafe routes that need no `Origin` (ADR 0003 §3): a messaging
/// provider cannot send one. Each verifies a signature over the raw body before any effect,
/// accepts no cookie or key, and changes only what that signature names.
const ORIGIN_EXEMPT: [(&str, &str); 2] = [
    ("POST", "/v1/webhooks/email/inbound/{adapter}"),
    ("POST", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}"),
];

fn exempt_from_origin(request: &Request) -> bool {
    matched_path(request)
        .is_some_and(|path| ORIGIN_EXEMPT.contains(&(request.method().as_str(), path)))
}

/// Whether the matched route accepts an API key as its principal: listed as a key route
/// and not as a non-key route (the coverage test holds the two lists disjoint and
/// complete over the document).
fn accepts_api_key(method: &str, path: &str) -> bool {
    KEY_ROUTES.contains(&(method, path)) && !NON_KEY_ROUTES.contains(&(method, path))
}

/// Rejects an unsafe request that no Bearer key authenticates and whose `Origin` is not
/// `PUBLIC_ORIGIN` (§7.1 steps 1–2). A malformed `Authorization` header answers `401`
/// only after the `Origin` check has passed; with a missing or foreign `Origin` the
/// answer is `403 csrf-rejected`, except that a well-formed API key whose lookup fails is
/// answered `503`, because the key may be valid.
pub async fn require_origin(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let unsafe_method = matches!(
        *request.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if unsafe_method && serves(&request) && matched_path(&request) == Some(MCP_PATH) {
        return require_mcp_origin(state, request, next).await;
    }
    if unsafe_method && serves(&request) && !exempt_from_origin(&request) {
        let lookup = if matched_path(&request)
            .is_some_and(|path| accepts_api_key(request.method().as_str(), path))
        {
            resolve_bearer(request.headers(), &state).await
        } else {
            Ok(None)
        };
        // A lookup that failed says nothing about the key: answer its error (a retryable 503)
        // instead of treating the request as one without a key. Nothing has run or been written.
        let key = match lookup {
            Ok(key) => key,
            Err(err) => return err.into_response(),
        };
        if key.is_none() && !origin_matches(request.headers(), state.auth.public_origin.as_deref())
        {
            return ApiError::CsrfRejected.into_response();
        }
        request.extensions_mut().insert(ResolvedBearer(key));
    }
    next.run(request).await
}

/// The `/mcp` path, where both kinds of key authenticate.
pub(crate) const MCP_PATH: &str = "/mcp";

/// Steps 1 and 2 on `/mcp` (MCP spec §6.1). A request with an `Authorization` header needs no
/// `Origin`, as agents send none, and authentication answers for a bad key; an `Origin` it does
/// send must be the public one, so a page that rebinds a name to this server cannot use a key.
/// That is safe without a key too: with this header nothing falls back to the session cookie.
/// A request without it is a session's, and needs the public `Origin`.
async fn require_mcp_origin(state: AppState, mut request: Request, next: Next) -> Response {
    let headers = request.headers();
    let matches = origin_matches(headers, state.auth.public_origin.as_deref());
    let needs_origin = !headers.contains_key(AUTHORIZATION) || headers.contains_key(ORIGIN);
    if needs_origin && !matches {
        return ApiError::CsrfRejected.into_response();
    }
    match resolve_mcp_bearer(headers, &state).await {
        Ok(bearer) => {
            request.extensions_mut().insert(ResolvedMcpBearer(bearer));
        }
        Err(err) => return err.into_response(),
    }
    next.run(request).await
}

fn matched_path(request: &Request) -> Option<&str> {
    request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str())
}

/// Whether the matched route serves the request's method, according to the router's OpenAPI metadata.
fn serves(request: &Request) -> bool {
    static SERVED: OnceLock<HashSet<(String, String)>> = OnceLock::new();
    let served = SERVED.get_or_init(|| {
        crate::openapi::served_document()
            .paths
            .paths
            .iter()
            .flat_map(|(path, item)| {
                [
                    ("POST", item.post.is_some()),
                    ("PUT", item.put.is_some()),
                    ("PATCH", item.patch.is_some()),
                    ("DELETE", item.delete.is_some()),
                ]
                .into_iter()
                .filter(|(_, served)| *served)
                .map(move |(method, _)| (path.clone(), method.to_owned()))
            })
            .collect()
    });
    request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|path| {
            served.contains(&(
                path.as_str().to_owned(),
                request.method().as_str().to_owned(),
            ))
        })
}

/// Whether a state-changing `GET` comes from another site: its `Sec-Fetch-Site` is present and is
/// not exactly one `same-origin` or `none`, or it carries an `Origin` that is not exactly one
/// `PUBLIC_ORIGIN`. A request with neither header (a client without fetch metadata) passes.
pub fn cross_site_read(headers: &HeaderMap, public_origin: Option<&str>) -> bool {
    static SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
    let mut sites = headers.get_all(&SEC_FETCH_SITE).iter();
    let site_rejected = match (sites.next(), sites.next()) {
        (None, _) => false,
        (Some(site), None) => !matches!(site.as_bytes(), b"same-origin" | b"none"),
        (Some(_), Some(_)) => true,
    };
    site_rejected || (headers.contains_key(ORIGIN) && !origin_matches(headers, public_origin))
}

fn origin_matches(headers: &HeaderMap, public_origin: Option<&str>) -> bool {
    let Some(public_origin) = public_origin else {
        return false;
    };
    let mut origins = headers.get_all(ORIGIN).iter();
    match (origins.next(), origins.next()) {
        (Some(origin), None) => origin.as_bytes() == public_origin.as_bytes(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn only_exactly_one_matching_origin_passes() {
        let public = Some("https://ats.example.com");
        assert!(origin_matches(
            &headers(&[("origin", "https://ats.example.com")]),
            public
        ));
        for case in [
            headers(&[]),
            headers(&[("origin", "https://evil.example.com")]),
            headers(&[("origin", "https://ats.example.com.evil.com")]),
            headers(&[("origin", "null")]),
            headers(&[
                ("origin", "https://ats.example.com"),
                ("origin", "https://ats.example.com"),
            ]),
        ] {
            assert!(!origin_matches(&case, public), "{case:?}");
        }
        assert!(!origin_matches(
            &headers(&[("origin", "https://ats.example.com")]),
            None
        ));
    }

    #[test]
    fn a_cross_site_read_is_recognized_by_fetch_metadata_or_origin() {
        let public = Some("https://ats.example.com");
        for case in [
            headers(&[]),
            headers(&[("sec-fetch-site", "same-origin")]),
            headers(&[("sec-fetch-site", "none")]),
            headers(&[("origin", "https://ats.example.com")]),
            headers(&[
                ("sec-fetch-site", "same-origin"),
                ("origin", "https://ats.example.com"),
            ]),
        ] {
            assert!(!cross_site_read(&case, public), "{case:?}");
        }
        for case in [
            headers(&[("sec-fetch-site", "cross-site")]),
            headers(&[("sec-fetch-site", "same-site")]),
            headers(&[("sec-fetch-site", "SAME-ORIGIN")]),
            headers(&[
                ("sec-fetch-site", "same-origin"),
                ("sec-fetch-site", "none"),
            ]),
            headers(&[("origin", "https://evil.example.com")]),
            headers(&[("origin", "null")]),
            headers(&[
                ("sec-fetch-site", "same-origin"),
                ("origin", "https://evil.example.com"),
            ]),
            headers(&[
                ("origin", "https://ats.example.com"),
                ("origin", "https://ats.example.com"),
            ]),
        ] {
            assert!(cross_site_read(&case, public), "{case:?}");
        }
        assert!(cross_site_read(
            &headers(&[("origin", "https://ats.example.com")]),
            None
        ));
        assert!(!cross_site_read(&headers(&[]), None));
    }

    /// The routes that need no `Origin` are a closed list of documented public routes
    /// (ADR 0003 §3): none accepts a key.
    #[test]
    fn the_origin_exemptions_are_the_signed_webhooks() {
        assert_eq!(
            ORIGIN_EXEMPT,
            [
                ("POST", "/v1/webhooks/email/inbound/{adapter}"),
                ("POST", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}")
            ]
        );
        for route in ORIGIN_EXEMPT {
            assert!(NON_KEY_ROUTES.contains(&route), "{route:?}");
        }
    }

    /// Every unsafe route is classified exactly once. Registering a route without a
    /// classification fails this test instead of silently accepting or refusing API keys.
    #[test]
    fn every_unsafe_operation_accepts_a_key_or_does_not() {
        let document = crate::openapi::served_document();
        let mut classified: Vec<(&str, String)> = Vec::new();
        for (path, item) in &document.paths.paths {
            for (method, operation) in [
                ("POST", &item.post),
                ("PUT", &item.put),
                ("PATCH", &item.patch),
                ("DELETE", &item.delete),
            ] {
                if operation.is_some() {
                    classified.push((method, path.clone()));
                }
            }
        }
        assert!(!classified.is_empty());
        for (method, path) in &classified {
            let in_key = KEY_ROUTES.contains(&(*method, path.as_str()));
            let in_non_key = NON_KEY_ROUTES.contains(&(*method, path.as_str()));
            assert!(
                in_key ^ in_non_key,
                "{method} {path} is classified {in_key}/{in_non_key}"
            );
        }
        for (method, path) in KEY_ROUTES.iter().chain(NON_KEY_ROUTES.iter()) {
            assert!(
                classified.iter().any(|(m, p)| m == method && p == path),
                "{method} {path} is not a documented operation"
            );
        }
    }
}
