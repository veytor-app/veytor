//! Sign-in, `GET /v1/me`, sign-out, session expiry, and the `Origin` check (ATS-001 S1 AC 4-9,
//! AC 14), on a real PostgreSQL 17 database with the injectable clock.

mod common;

use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::UserStatus;
use ats_core::auth::password::{self, MEMORY_KIB};
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use common::{AuthApp, ORIGIN, me, send, sign_in, sign_out};
use serde_json::Value;

const PASSWORD: &str = "correct horse battery staple";

fn advance(clock: &ManualClock, by: Duration) {
    clock.advance(by);
}

/// AC 4: the right slug, email, and password with the right `Origin` sign in and set the
/// cookie with exactly the required attributes.
#[tokio::test]
async fn signing_in_returns_me_and_a_host_only_secure_cookie() {
    let app = AuthApp::new().await;
    common::assert_rls_applies(&app.pool).await;
    let created = app.bootstrap("acme", "ana@example.com", PASSWORD).await;

    let response = sign_in(&app.router, "acme", "  Ana@Example.com ", PASSWORD).await;

    assert_eq!(response.status, 200, "{}", response.text);
    let cookie = response.set_cookie();
    let token = response.session_cookie();
    assert_eq!(
        cookie,
        format!("__Host-veytor_session={token}; HttpOnly; Secure; SameSite=Lax; Path=/")
    );
    assert!(!cookie.to_ascii_lowercase().contains("domain"));
    assert_eq!(token.len(), 43, "32 random bytes, base64url");
    assert_eq!(response.headers["cache-control"], "no-store");
    let body = response.json();
    assert_eq!(body["user"]["email"], "ana@example.com");
    assert_eq!(
        body["organization"]["id"],
        created.organization_id.to_string()
    );
}

/// AC 4: a missing or foreign `Origin` gets `403 csrf-rejected` and no cookie.
#[tokio::test]
async fn sign_in_without_the_public_origin_is_rejected_without_a_cookie() {
    let app = AuthApp::new().await;
    app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let body = serde_json::json!({
        "organization_slug": "acme", "email": "ana@example.com", "password": PASSWORD,
    })
    .to_string();

    for origin in [
        None,
        Some("https://evil.example.com"),
        Some("null"),
        Some("http://ats.veytor.test"),
    ] {
        let mut builder =
            Request::post("/v1/auth/sessions").header("content-type", "application/json");
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        let request = common::from_peer(
            builder.body(Body::from(body.clone())).unwrap(),
            common::PEER,
        );
        let response = send(&app.router, request).await;
        response.assert_problem(
            "urn:talvoro:problem:csrf-rejected",
            "CSRF Rejected",
            403,
            "/v1/auth/sessions",
        );
        assert!(response.headers.get("set-cookie").is_none(), "{origin:?}");
    }
    assert_eq!(
        app.passwords.verifications(),
        0,
        "rejected before the handler"
    );
}

/// AC 5: `GET /v1/me` returns the edition, the user, the organization with its slug, the
/// business unit, and the owner's permissions; without the cookie, `401 unauthenticated`.
#[tokio::test]
async fn me_describes_the_owner_and_requires_a_session() {
    let app = AuthApp::new().await;
    let created = app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let token = sign_in(&app.router, "acme", "ana@example.com", PASSWORD)
        .await
        .session_cookie();

    let response = me(&app.router, &token).await;

    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.headers["cache-control"], "no-store");
    let body = response.json();
    let unit = created.business_unit_id.to_string();
    assert_eq!(
        body,
        serde_json::json!({
            "edition": "community",
            "enterprise_modules": [],
            "user": {
                "id": created.owner_id.to_string(),
                "email": "ana@example.com",
                "display_name": "Owner Name",
                "org_role": "owner",
            },
            "organization": {
                "id": created.organization_id.to_string(),
                "slug": "acme",
                "name": "acme Inc.",
            },
            "business_units": [{
                "id": unit,
                "name": "acme Inc.",
                "country_code": "BR",
                "currency_code": "BRL",
                "distance_unit": "km",
                "is_external_client": false,
                "archived": false,
                "role": null,
            }],
            "permissions": {
                "organization": [
                    "organization.read", "organization.manage", "owners.manage", "users.read",
                    "users.manage", "business_units.manage", "roles.read", "api_keys.manage",
                    "llm_credentials.manage", "privacy.read", "privacy.manage", "sso.manage",
                    "messaging.manage",
                    "license.read", "mcp_keys.manage_own", "webhooks.manage",
                ],
                "business_units": {
                    unit.clone(): [
                        "business_unit.read", "jobs.read", "jobs.manage", "jobs.approve",
                        "applications.read", "applications.manage",
                        "offers.read", "offers.manage", "offers.approve",
                        "candidates.read", "candidates.manage", "candidates.pii.read", "interviews.feedback.write",
                        "scorecards.read_all",
                        "screening.read",
                        "screening.manage",
                        "career_site.manage",
                        "analytics.read",
                        "outreach.manage",
                        "outreach.read",
                        "spam.review",
                        "referrals.create",
                        "scheduling.read",
                        "scheduling.manage",
                        "imports.manage",
                        "assessments.read",
                        "assessments.manage",
                        "interviews.read",
                        "interviews.manage",
                    ],
                },
            },
        })
    );

    common::get(&app.router, "/v1/me").await.assert_problem(
        "urn:talvoro:problem:unauthenticated",
        "Unauthenticated",
        401,
        "/v1/me",
    );
    me(&app.router, "not-a-token").await.assert_problem(
        "urn:talvoro:problem:unauthenticated",
        "Unauthenticated",
        401,
        "/v1/me",
    );
}

/// ADR 0003 §1: a cookie and an `Authorization` header together are `401`, as is a Bearer
/// header alone until API keys exist.
#[tokio::test]
async fn more_than_one_credential_is_unauthenticated() {
    let app = AuthApp::new().await;
    app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let token = sign_in(&app.router, "acme", "ana@example.com", PASSWORD)
        .await
        .session_cookie();

    for headers in [
        vec![
            ("cookie", format!("__Host-veytor_session={token}")),
            ("authorization", "Bearer tlv_aaaaaaaaaaaaaaaa_b".to_owned()),
        ],
        vec![("authorization", "Bearer tlv_aaaaaaaaaaaaaaaa_b".to_owned())],
    ] {
        let mut builder = Request::get("/v1/me");
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        let response = send(&app.router, builder.body(Body::empty()).unwrap()).await;
        assert_eq!(response.status, 401, "{}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:unauthenticated"
        );
    }
}

/// AC 6: unknown slug, unknown email, wrong password, deactivated user, and a user without a
/// password get identical bodies, and each runs the Argon2id verifier exactly once.
#[tokio::test]
async fn every_credential_failure_is_identical_and_verifies_once() {
    let app = AuthApp::new().await;
    let created = app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let deactivated = testing::insert_user(
        &app.pool,
        created.organization_id,
        "dee@example.com",
        ats_core::auth::OrgRole::Admin,
        Some(&password::hash_with_params(PASSWORD, MEMORY_KIB, 2, 1)),
    )
    .await;
    testing::set_user_status(&app.pool, deactivated, UserStatus::Deactivated).await;
    testing::insert_user(
        &app.pool,
        created.organization_id,
        "nopass@example.com",
        ats_core::auth::OrgRole::Member,
        None,
    )
    .await;

    let cases = [
        ("unknown slug", "nope", "ana@example.com", PASSWORD),
        ("unknown email", "acme", "zoe@example.com", PASSWORD),
        (
            "wrong password",
            "acme",
            "ana@example.com",
            "wrong horse battery staple",
        ),
        ("deactivated user", "acme", "dee@example.com", PASSWORD),
        ("no password", "acme", "nopass@example.com", PASSWORD),
    ];
    let mut bodies = Vec::new();
    for (case, slug, email, password) in cases {
        let before = app.passwords.verifications();
        let response = sign_in(&app.router, slug, email, password).await;
        assert_eq!(
            app.passwords.verifications() - before,
            1,
            "{case}: one Argon2id verification"
        );
        response.assert_problem(
            "urn:talvoro:problem:invalid-credentials",
            "Invalid Credentials",
            401,
            "/v1/auth/sessions",
        );
        assert!(response.headers.get("set-cookie").is_none(), "{case}");
        let mut body = response.json();
        body.as_object_mut().unwrap().remove("trace_id");
        bodies.push((case, body));
    }
    for (case, body) in &bodies[1..] {
        assert_eq!(body, &bodies[0].1, "{case} differs from {}", bodies[0].0);
    }
}

/// AC 6: the same email in two organizations signs in only to the organization of the slug.
#[tokio::test]
async fn the_slug_selects_the_account_when_an_email_is_in_two_organizations() {
    let app = AuthApp::new().await;
    let acme = app.bootstrap("acme", "sam@example.com", PASSWORD).await;
    let other_password = "another long password";
    let globex = app
        .bootstrap("globex", "sam@example.com", other_password)
        .await;

    let response = sign_in(&app.router, "acme", "sam@example.com", PASSWORD).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json()["organization"]["id"],
        acme.organization_id.to_string()
    );
    let response = sign_in(&app.router, "globex", "sam@example.com", other_password).await;
    assert_eq!(
        response.json()["organization"]["id"],
        globex.organization_id.to_string()
    );
    // Acme's password does not open Globex's account, nor the reverse.
    assert_eq!(
        sign_in(&app.router, "globex", "sam@example.com", PASSWORD)
            .await
            .status,
        401
    );
    assert_eq!(
        sign_in(&app.router, "acme", "sam@example.com", other_password)
            .await
            .status,
        401
    );
}

/// AC 7: sign-out returns `204`, clears the cookie, and the old cookie then gets `401`;
/// without a session it still returns `204`.
#[tokio::test]
async fn signing_out_ends_the_session_and_clears_the_cookie() {
    let app = AuthApp::new().await;
    app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let token = sign_in(&app.router, "acme", "ana@example.com", PASSWORD)
        .await
        .session_cookie();
    let other = sign_in(&app.router, "acme", "ana@example.com", PASSWORD)
        .await
        .session_cookie();

    let response = sign_out(&app.router, Some(&token), Some(ORIGIN)).await;

    assert_eq!(response.status, 204, "{}", response.text);
    response.assert_clears("session");
    assert_eq!(me(&app.router, &token).await.status, 401);
    assert_eq!(
        me(&app.router, &other).await.status,
        200,
        "another session of the same user survives"
    );

    for token in [None, Some(token.as_str()), Some("garbage")] {
        let response = sign_out(&app.router, token, Some(ORIGIN)).await;
        assert_eq!(response.status, 204, "{token:?}: {}", response.text);
        response.assert_clears("session");
    }
}

/// AC 9: a cookie-authenticated sign-out without a matching `Origin` gets `403 csrf-rejected`
/// and the session survives.
#[tokio::test]
async fn sign_out_without_the_public_origin_keeps_the_session() {
    let app = AuthApp::new().await;
    app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let token = sign_in(&app.router, "acme", "ana@example.com", PASSWORD)
        .await
        .session_cookie();

    for origin in [None, Some("https://evil.example.com")] {
        let response = sign_out(&app.router, Some(&token), origin).await;
        response.assert_problem(
            "urn:talvoro:problem:csrf-rejected",
            "CSRF Rejected",
            403,
            "/v1/auth/sessions/current",
        );
        assert!(response.headers.get("set-cookie").is_none());
    }
    assert_eq!(me(&app.router, &token).await.status, 200);
}

/// AC 8: on the injectable clock, a session unused for 12 hours and a session older than
/// 7 days both get `401`. Use within the idle timeout keeps a session alive until the
/// absolute timeout.
#[tokio::test]
async fn sessions_expire_after_12_idle_hours_and_after_7_days() {
    let app = AuthApp::new().await;
    app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let sign_in_now = || sign_in(&app.router, "acme", "ana@example.com", PASSWORD);

    // Idle: used once after 11 h 59 min (the idle expiry moves), then unused for 12 hours.
    let idle = sign_in_now().await.session_cookie();
    advance(&app.clock, Duration::from_secs(12 * 3600 - 60));
    assert_eq!(me(&app.router, &idle).await.status, 200);
    advance(&app.clock, Duration::from_secs(12 * 3600 - 1));
    assert_eq!(me(&app.router, &idle).await.status, 200);
    advance(&app.clock, Duration::from_secs(12 * 3600));
    me(&app.router, &idle).await.assert_problem(
        "urn:talvoro:problem:unauthenticated",
        "Unauthenticated",
        401,
        "/v1/me",
    );

    // Absolute: used every 11 hours, it still ends 7 days after sign-in.
    let busy = sign_in_now().await.session_cookie();
    let mut elapsed = Duration::ZERO;
    let seven_days = Duration::from_secs(7 * 24 * 3600);
    while elapsed + Duration::from_secs(11 * 3600) < seven_days {
        advance(&app.clock, Duration::from_secs(11 * 3600));
        elapsed += Duration::from_secs(11 * 3600);
        assert_eq!(
            me(&app.router, &busy).await.status,
            200,
            "after {elapsed:?}"
        );
    }
    advance(&app.clock, seven_days - elapsed);
    assert_eq!(me(&app.router, &busy).await.status, 401);
}

/// AC 6 (S1 has no deactivation API): a deactivated user's existing session stops working.
#[tokio::test]
async fn a_deactivated_users_session_stops_working() {
    let app = AuthApp::new().await;
    let created = app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let token = sign_in(&app.router, "acme", "ana@example.com", PASSWORD)
        .await
        .session_cookie();
    testing::set_user_status(&app.pool, created.owner_id, UserStatus::Deactivated).await;
    assert_eq!(me(&app.router, &token).await.status, 401);
}

/// AC 14: the stored hash is an Argon2id PHC string with at least the §7.3 parameters, and a
/// weaker hash is upgraded at the next sign-in.
#[tokio::test]
async fn hashes_meet_the_policy_and_weaker_ones_are_upgraded_at_sign_in() {
    let app = AuthApp::new().await;
    let created = app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let stored = testing::password_hash(&app.pool, created.owner_id)
        .await
        .unwrap();
    assert!(stored.starts_with("$argon2id$v=19$"), "{stored}");
    let (algorithm, memory, iterations, lanes) = password::parameters(&stored).unwrap();
    assert_eq!(algorithm, "argon2id");
    assert!(memory >= 19 * 1024 && iterations >= 2 && lanes >= 1);

    let weak_user = testing::insert_user(
        &app.pool,
        created.organization_id,
        "weak@example.com",
        ats_core::auth::OrgRole::Admin,
        Some(&password::hash_with_params(PASSWORD, 4 * 1024, 1, 1)),
    )
    .await;
    let response = sign_in(&app.router, "acme", "weak@example.com", PASSWORD).await;
    assert_eq!(response.status, 200, "{}", response.text);

    let upgraded = testing::password_hash(&app.pool, weak_user).await.unwrap();
    assert_eq!(
        password::parameters(&upgraded),
        Some(("argon2id".to_owned(), 19 * 1024, 2, 1))
    );
    // The new hash still verifies the same password.
    assert_eq!(
        sign_in(&app.router, "acme", "weak@example.com", PASSWORD)
            .await
            .status,
        200
    );
    let unchanged = testing::password_hash(&app.pool, weak_user).await.unwrap();
    assert_eq!(unchanged, upgraded, "a hash at the policy is not rehashed");
}

/// Spec §7.3: a missing field is `422 validation-failed` (after the `Origin` check).
#[tokio::test]
async fn a_malformed_sign_in_body_is_a_validation_error() {
    let app = AuthApp::new().await;
    let request = Request::post("/v1/auth/sessions")
        .header("content-type", "application/json")
        .header("origin", ORIGIN)
        .body(Body::from(
            r#"{"organization_slug":"acme","email":"a@b.co"}"#,
        ))
        .unwrap();
    let response = send(&app.router, request).await;
    assert_eq!(response.status, 422, "{}", response.text);
    let body: Value = response.json();
    assert_eq!(body["errors"][0]["pointer"], "");
    assert_eq!(app.passwords.verifications(), 0);
}

#[tokio::test]
async fn a_password_sign_in_clears_the_1_0_0_session_cookie() {
    let app = AuthApp::new().await;
    app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let request = common::sign_in_request("acme", "ana@example.com", PASSWORD);

    let response = send(&app.router, common::with_old_cookie(request, "session")).await;

    assert_eq!(response.status, 200, "{}", response.text);
    response.assert_sets_and_clears_old("session");
}

/// ADR 0019: a session of 1.0.0 stays signed in under its old cookie name, the new name alone
/// counts when both are sent, and sign-out clears both.
#[tokio::test]
async fn a_session_cookie_of_1_0_0_still_signs_in_and_sign_out_clears_both_names() {
    let app = AuthApp::new().await;
    app.bootstrap("acme", "ana@example.com", PASSWORD).await;
    let token = sign_in(&app.router, "acme", "ana@example.com", PASSWORD)
        .await
        .session_cookie();
    let old = format!("__Host-talvoro_session={token}");
    let new = format!("__Host-veytor_session={token}");

    for (cookie, status) in [
        (old.clone(), 200),
        (format!("{new}; __Host-talvoro_session=stale"), 200),
        (format!("{old}; __Host-veytor_session=stale"), 401),
    ] {
        let request = Request::get("/v1/me")
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap();
        let response = send(&app.router, request).await;
        assert_eq!(response.status, status, "{cookie}: {}", response.text);
    }

    let request = Request::delete("/v1/auth/sessions/current")
        .header("cookie", &old)
        .header("origin", ORIGIN)
        .body(Body::empty())
        .unwrap();
    let response = send(&app.router, request).await;

    assert_eq!(response.status, 204, "{}", response.text);
    response.assert_clears("session");
    me(&app.router, &token).await.assert_problem(
        "urn:talvoro:problem:unauthenticated",
        "Unauthenticated",
        401,
        "/v1/me",
    );
}
