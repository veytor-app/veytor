//! Enterprise license spec §6.5, the coverage rule: (b) every operation annotated
//! `x-enterprise-module` refuses an organization whose license lacks the module, or answers its
//! documented public exception; (c) every Enterprise implementation the build composes is in the
//! registry, and shows the Community behaviour without its module. Part (a) is in
//! `crates/ats-api/tests/permission_matrix.rs`.
#![cfg(feature = "enterprise")]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ats_core::ai::{BoxFuture, ManualClock};
use ats_core::extensions::Extensions;
use ats_core::extensions::license::{
    EnterpriseFeature, EnterpriseModule, LicenseGate, LicenseStatus,
};
use ats_core::extensions::sso::{
    AuthorizationEndpoint, CodeExchange, DiscoveryError, DiscoveryMode, ExchangeError, SsoProvider,
    VerifiedIdentity,
};
use ats_core::ids::OrganizationId;
use ats_core::testing;
use ats_ee::gated::{Licensed, REGISTRY};
use axum::body::Body;
use axum::http::Request;
use jiff::Timestamp;
use serde_json::{Value, json};
use tower::ServiceExt;

use common::{
    ALL_MODULES, EnterpriseApp, ORIGIN, assert_problem, license_key, licensed_extensions, now,
};

fn export_body() -> Value {
    json!({ "pack": "dpo", "from": "2026-01-01T00:00:00Z", "to": "2026-02-01T00:00:00Z" })
}

fn sso_body() -> Value {
    json!({
        "issuer": "https://identity.example.com/",
        "client_id": "client",
        "client_secret": "synthetic-oidc-secret",
        "allowed_email_domains": ["example.com"],
        "enabled": true,
    })
}

/// A normal request of each annotated operation.
fn request_body(method: &str, path: &str) -> Value {
    match (method, path) {
        ("post", "/v1/compliance-exports") => export_body(),
        ("put", "/v1/sso/oidc") => sso_body(),
        ("post", "/v1/auth/sso/start") => {
            json!({ "organization_slug": "acme", "email": "owner@example.com" })
        }
        ("get" | "delete", "/v1/sso/oidc") | ("get", "/v1/auth/sso/callback") => Value::Null,
        (
            "post",
            "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/ai",
        ) => json!({"stage_id": uuid::Uuid::new_v4()}),
        ("post", "/v1/interview-room/consent") => {
            json!({"notice_version":1,"notice_sha256":"a".repeat(64)})
        }
        ("post", "/v1/interview-room/attempts") => json!({"mode":"practice"}),
        (
            "post",
            "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/resend"
            | "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/cancel"
            | "/v1/interview-room/opt-out"
            | "/v1/interview-room/attempts/{attempt_id}/answers"
            | "/v1/interview-room/attempts/{attempt_id}/end",
        )
        | (
            "get",
            "/v1/interview-room"
            | "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/attempts",
        )
        | ("put", "/v1/interview-room/attempts/{attempt_id}/recording") => Value::Null,
        _ => panic!("add a request for the annotated operation {method} {path}"),
    }
}

/// Every annotated operation of the document, with its module.
fn annotated() -> Vec<(String, String, String)> {
    let document = serde_json::to_value(ats_api::openapi::document()).expect("the document");
    let mut found = Vec::new();
    for (path, item) in document["paths"].as_object().expect("paths") {
        for (method, operation) in item.as_object().expect("a path item") {
            if let Some(module) = operation["x-enterprise-module"].as_str() {
                found.push((method.clone(), path.clone(), module.to_owned()));
            }
        }
    }
    assert!(!found.is_empty());
    found
}

#[tokio::test]
async fn every_annotated_operation_refuses_an_organization_without_its_module() {
    let mut app = EnterpriseApp::new().await;
    for (method, path, module) in annotated() {
        // `base` needs only a valid license, so it is refused to an organization without one.
        let organization = if module == "base" {
            OrganizationId::new()
        } else {
            assert!(ALL_MODULES.contains(&module.as_str()), "{path}: {module}");
            app.organization
        };
        let others: Vec<&str> = ALL_MODULES.into_iter().filter(|m| *m != module).collect();
        app.set_extensions(licensed_extensions(&license_key(
            organization,
            &others,
            "2099-01-01T00:00:00Z",
        )));
        let session = (!path.starts_with("/v1/auth/")).then_some(app.owner_session.as_str());
        let uri = path
            .replace("{business_unit_id}", &app.unit.to_string())
            .replace("{application_id}", &uuid::Uuid::new_v4().to_string())
            .replace("{interview_id}", &uuid::Uuid::new_v4().to_string())
            .replace("{attempt_id}", &uuid::Uuid::new_v4().to_string());
        let response = app
            .send(
                &method.to_uppercase(),
                &uri,
                session,
                request_body(&method, &path),
            )
            .await;
        match path.as_str() {
            "/v1/auth/sso/start" => assert_problem(&response, 400, "sso-not-available"),
            "/v1/auth/sso/callback" => {
                assert_eq!(response.status, 303, "{}", response.text);
                let location = response.headers["location"].to_str().expect("a location");
                assert!(location.starts_with("/auth/sign-in?sso_error="));
            }
            _ => assert_problem(&response, 403, "enterprise-feature"),
        }
    }
}

/// The composed `Extensions` against the registry, so an implementation added without an entry
/// fails. Module-off behaviour: `pii_masker` in `license_fallback.rs`, the others here.
#[test]
fn the_registry_lists_every_enterprise_implementation() {
    let describe = |extensions: Extensions| {
        // Every field by name: a new one does not compile until it is listed here.
        let Extensions {
            edition: _,
            pii_masker,
            compliance_exporter,
            sso_provider,
            code_channel,
            license: _,
            // Both editions launch nothing until the Enterprise checklists (offers spec S3).
            onboarding: _,
            // Both builds use the disabled implementation until the room is wired.
            interviewer: _,
        } = extensions;
        [
            ("pii_masker", format!("{pii_masker:?}")),
            ("compliance_exporter", format!("{compliance_exporter:?}")),
            ("sso_provider", format!("{sso_provider:?}")),
            ("code_channel", format!("{code_channel:?}")),
        ]
    };
    let enterprise: Vec<&str> = describe(licensed_extensions(""))
        .into_iter()
        .zip(describe(Extensions::community()))
        .filter(|(composed, community)| composed != community)
        .map(|(composed, _)| composed.0)
        .collect();
    assert_eq!(enterprise, REGISTRY.map(|(name, _)| name));
}

/// Counts the exchanges, so a test can show the provider was never contacted.
#[derive(Debug, Default)]
struct StubProvider {
    exchanges: Arc<AtomicUsize>,
}

impl SsoProvider for StubProvider {
    fn available(&self, _organization: OrganizationId, _now: Timestamp) -> bool {
        true
    }

    fn discover<'a>(
        &'a self,
        _issuer: &'a str,
        _mode: DiscoveryMode,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>> {
        Box::pin(async {
            Ok("https://identity.example.com/authorize"
                .parse()
                .expect("a URL"))
        })
    }

    fn exchange<'a>(
        &'a self,
        _request: CodeExchange<'a>,
    ) -> BoxFuture<'a, Result<VerifiedIdentity, ExchangeError>> {
        self.exchanges.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(VerifiedIdentity {
                email: Some("owner@example.com".to_owned()),
                email_verified: Some(true),
            })
        })
    }
}

#[tokio::test]
async fn a_flow_started_while_licensed_fails_at_expiry_without_reaching_the_provider() {
    let mut app = EnterpriseApp::new().await;
    let expires_at = now() + jiff::SignedDuration::from_secs(60);
    let mut extensions = licensed_extensions(&license_key(
        app.organization,
        &ALL_MODULES,
        &expires_at.to_string(),
    ));
    let provider = StubProvider::default();
    let exchanges = provider.exchanges.clone();
    extensions.sso_provider = Some(Arc::new(Licensed::new(
        provider,
        extensions.license.clone(),
    )));
    app.set_extensions(extensions);

    let owner = app.owner_session.clone();
    let saved = app
        .send("PUT", "/v1/sso/oidc", Some(&owner), sso_body())
        .await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    let started = app
        .send(
            "POST",
            "/v1/auth/sso/start",
            None,
            json!({ "organization_slug": "acme", "email": "owner@example.com" }),
        )
        .await;
    assert_eq!(started.status, 200, "{}", started.text);
    let cookie = started.headers["set-cookie"]
        .to_str()
        .expect("the flow cookie")
        .split(';')
        .next()
        .expect("a name and a value")
        .to_owned();
    let state = started.json["authorization_url"]
        .as_str()
        .expect("a URL")
        .split(['?', '&'])
        .find_map(|pair| pair.strip_prefix("state="))
        .expect("a state")
        .to_owned();

    app.clock.advance(std::time::Duration::from_secs(60));
    let sessions = testing::snapshot(&app.pool, "sessions").await;
    let request = Request::builder()
        .uri(format!("/v1/auth/sso/callback?code=code&state={state}"))
        .header("origin", ORIGIN)
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("a request");
    let response = app
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("a response");
    assert_eq!(response.status(), 303);
    let location = response.headers()["location"].to_str().expect("a location");
    assert!(
        location.starts_with("/auth/sign-in?sso_error="),
        "{location}"
    );
    assert_eq!(exchanges.load(Ordering::SeqCst), 0);
    assert_eq!(testing::snapshot(&app.pool, "sessions").await, sessions);
}

/// Advances the clock as soon as the request's license status has been read.
#[derive(Debug)]
struct ExpiresAfterAdmission {
    inner: Arc<dyn LicenseGate>,
    clock: Arc<ManualClock>,
}

impl LicenseGate for ExpiresAfterAdmission {
    fn status(&self, organization: OrganizationId, at: Timestamp) -> LicenseStatus {
        let status = self.inner.status(organization, at);
        self.clock.advance(std::time::Duration::from_secs(120));
        status
    }

    fn allows(
        &self,
        organization: OrganizationId,
        feature: EnterpriseFeature,
        at: Timestamp,
    ) -> bool {
        self.inner.allows(organization, feature, at)
    }

    fn any_valid(&self, at: Timestamp) -> bool {
        self.inner.any_valid(at)
    }

    fn log_startup_events(&self) {}
}

/// ADR 0003 §5, A3: the handler and the extension it calls see the instant of admission, even
/// when the license expires between them.
#[tokio::test]
async fn an_export_admitted_while_licensed_completes_across_the_expiry() {
    let mut app = EnterpriseApp::new().await;
    let expires_at = now() + jiff::SignedDuration::from_secs(60);
    let mut extensions = licensed_extensions(&license_key(
        app.organization,
        &[EnterpriseModule::AdvancedComplianceExports.as_str()],
        &expires_at.to_string(),
    ));
    let gate = extensions.license.clone();
    extensions.compliance_exporter = Arc::new(Licensed::new(app.exporter(), gate.clone()));
    extensions.license = Arc::new(ExpiresAfterAdmission {
        inner: gate,
        clock: app.clock.clone(),
    });
    app.set_extensions(extensions);

    let owner = app.owner_session.clone();
    let first = app
        .send(
            "POST",
            "/v1/compliance-exports",
            Some(&owner),
            export_body(),
        )
        .await;
    assert_eq!(first.status, 200, "{}", first.text);
    let next = app
        .send(
            "POST",
            "/v1/compliance-exports",
            Some(&owner),
            export_body(),
        )
        .await;
    assert_problem(&next, 403, "enterprise-feature");
}
