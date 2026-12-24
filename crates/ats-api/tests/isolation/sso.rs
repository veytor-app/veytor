//! The generated tenant-isolation case with the Enterprise OIDC routes enabled.

use std::sync::Arc;

use ats_api::app::{AuthConfig, LayerConfig, router};
use ats_core::ai::BoxFuture;
use ats_core::auth::OrgRole;
use ats_core::extensions::Edition;
use ats_core::extensions::sso::{
    AuthorizationEndpoint, CodeExchange, DiscoveryError, DiscoveryMode, ExchangeError, SsoProvider,
    VerifiedIdentity,
};
use ats_core::testing::{self, TenantDigest};
use serde_json::json;

use super::operations::assert_others_unchanged;
use crate::common::{self, AuthApp, world::Tenant};

const CONFIG: &str = "/v1/sso/oidc";

#[derive(Debug)]
struct Provider {
    issuer: String,
    email: String,
}

impl SsoProvider for Provider {
    fn available(
        &self,
        _organization: ats_core::ids::OrganizationId,
        _now: jiff::Timestamp,
    ) -> bool {
        true
    }
    fn discover<'a>(
        &'a self,
        _issuer: &'a str,
        _mode: DiscoveryMode,
        _now: jiff::Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>> {
        Box::pin(async { Ok("https://identity.example.com/authorize".parse().unwrap()) })
    }

    fn exchange<'a>(
        &'a self,
        request: CodeExchange<'a>,
    ) -> BoxFuture<'a, Result<VerifiedIdentity, ExchangeError>> {
        Box::pin(async move {
            if request.issuer != self.issuer {
                return Err(ExchangeError::IdTokenInvalid);
            }
            Ok(VerifiedIdentity {
                email: Some(self.email.clone()),
                email_verified: Some(true),
            })
        })
    }
}

fn issuer(tenant: &Tenant) -> String {
    format!("https://identity.example.com/{}/", tenant.id)
}

pub(super) async fn run(app: &AuthApp, digest: &TenantDigest, own: &Tenant, target: &Tenant) {
    let account = &own.users[0];
    testing::insert_user(&app.pool, target.id, &account.email, OrgRole::Member, None).await;
    let state = common::state(app.pool.clone());
    let mut extensions = state.extensions.clone();
    extensions.edition = Edition::Enterprise;
    extensions.sso_provider = Some(Arc::new(Provider {
        issuer: issuer(own),
        email: account.email.clone(),
    }));
    let router = router(
        state
            .with_auth(AuthConfig {
                public_origin: Some(common::ORIGIN.into()),
                ..AuthConfig::default()
            })
            .with_clock(app.clock.clone())
            .with_extensions(extensions)
            .with_secrets(common::test_secret_keys()),
        LayerConfig::default(),
    );
    let target_session = save(app, digest, &router, target).await;
    let session = save(app, digest, &router, own).await;

    let before = digest.read(&app.pool).await;
    let response = common::call(&router, "GET", CONFIG, &session, None).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["issuer"], issuer(own));
    assert_eq!(digest.read(&app.pool).await, before);

    let response = common::send(
        &router,
        common::session_request(
            "POST",
            "/v1/auth/sso/start",
            None,
            Some(&json!({ "organization_slug": own.slug, "email": account.email })),
        ),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let authorization: AuthorizationEndpoint = response.json()["authorization_url"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let state = authorization
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1;
    let flow_cookie = response.set_cookie().split(';').next().unwrap();
    let after_start = digest.read(&app.pool).await;
    assert_others_unchanged(&before, &after_start, own, "OIDC start");

    let response = common::send(
        &router,
        axum::http::Request::get(format!(
            "/v1/auth/sso/callback?code=test-code&state={state}"
        ))
        .header("cookie", flow_cookie)
        .body(axum::body::Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(response.status, 303);
    assert_eq!(response.headers["location"], "/");
    let callback_session = response
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| value.strip_prefix("__Host-talvoro_session="))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let after_callback = digest.read(&app.pool).await;
    assert_others_unchanged(&after_start, &after_callback, own, "OIDC callback");
    let response = common::call(&router, "GET", "/v1/me", callback_session, None).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["user"]["id"], account.id.to_string());

    let response = common::call(&router, "DELETE", CONFIG, &session, None).await;
    assert_eq!(response.status, 204);
    let after_delete = digest.read(&app.pool).await;
    assert_others_unchanged(
        &after_callback,
        &after_delete,
        own,
        "OIDC configuration deletion",
    );
    let response = common::call(&router, "GET", CONFIG, &target_session, None).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["issuer"], issuer(target));
}

async fn save(
    app: &AuthApp,
    digest: &TenantDigest,
    router: &axum::Router,
    tenant: &Tenant,
) -> String {
    let owner = testing::insert_user(
        &app.pool,
        tenant.id,
        "oidc-isolation-owner@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let session = common::session_for(&app.pool, tenant.id, owner).await;
    let before = digest.read(&app.pool).await;
    let (_, domain) = tenant.users[0].email.rsplit_once('@').unwrap();
    let response = common::call(
        router,
        "PUT",
        CONFIG,
        &session,
        Some(json!({
            "issuer": issuer(tenant),
            "client_id": tenant.id.to_string(),
            "client_secret": "synthetic-oidc-secret",
            "allowed_email_domains": [domain],
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["issuer"], issuer(tenant));
    let after = digest.read(&app.pool).await;
    assert_others_unchanged(&before, &after, tenant, "OIDC configuration write");
    session
}
