//! Enterprise enforces the same API key grants as Community.
#![cfg(feature = "enterprise")]

mod common;

use ats_core::auth::api_keys::ApiKeyToken;
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole};
use ats_core::ids::ApiKeyId;
use ats_core::repo;
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use sqlx::Connection;
use tower::ServiceExt;

use common::{EnterpriseApp, assert_problem, now};

#[tokio::test]
async fn enterprise_rejects_unsupported_key_grants_at_creation() {
    let app = EnterpriseApp::new().await;
    testing::set_business_unit_state(&app.pool, app.unit, false, true).await;
    for role in ["client_reviewer", "owner", "member", "unknown"] {
        let response = app.send(
            "POST", "/v1/api-keys", Some(&app.owner_session),
            json!({ "name": "Unsupported", "grant": { "role": role, "business_unit_id": app.unit } }),
        ).await;
        assert_eq!(response.status, 422, "{role}");
        assert_problem(&response, 422, "validation-failed");
    }
    assert!(testing::snapshot(&app.pool, "api_keys").await.is_empty());

    for grant in [
        json!({ "role": "admin", "business_unit_id": app.unit }),
        json!({ "role": "recruiter" }),
    ] {
        let response = app
            .send(
                "POST",
                "/v1/api-keys",
                Some(&app.owner_session),
                json!({ "name": "Invalid pairing", "grant": grant }),
            )
            .await;
        assert_problem(&response, 422, "validation-failed");
    }
    assert!(testing::snapshot(&app.pool, "api_keys").await.is_empty());
}

/// Writes a key row directly, then rewrites its grant columns by hand when asked: the
/// row another build or a hand edit could store.
async fn stored_key(
    app: &EnterpriseApp,
    name: &str,
    grant: ApiKeyGrant,
    rewrite: Option<(&str, Option<ats_core::ids::BusinessUnitId>)>,
) -> String {
    let token = ApiKeyToken::generate();
    let exposed = token.expose().to_owned();
    let id = ApiKeyId::new();
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    repo::api_keys::create(
        &mut tx,
        &repo::api_keys::NewApiKey {
            id,
            token: &token,
            name,
            grant,
            created_by: app.owner,
            now: now(),
            expires_at: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    if let Some((role, unit)) = rewrite {
        let mut connection = app.pool.acquire().await.unwrap();
        let mut tx = connection.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(app.organization.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let updated = sqlx::query(
            "UPDATE api_keys SET grant_role = $3, business_unit_id = $4 \
             WHERE organization_id = $1 AND id = $2",
        )
        .bind(app.organization.as_uuid())
        .bind(id.as_uuid())
        .bind(role)
        .bind(unit.map(|u| u.as_uuid()))
        .execute(&mut *tx)
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);
        tx.commit().await.unwrap();
    }
    exposed
}

async fn get_users_status(app: &EnterpriseApp, key: &str) -> u16 {
    let request = Request::get("/v1/users")
        .header("authorization", format!("Bearer {key}"))
        .body(Body::empty())
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    response.status().as_u16()
}

/// S8a2 item 10, Enterprise build: a stored grant outside §5.5 gets `401` on
/// `GET /v1/users`; a valid control key gets `200` on the same path.
#[tokio::test]
async fn enterprise_refuses_stored_grants_outside_the_contract() {
    let app = EnterpriseApp::new().await;
    testing::set_business_unit_state(&app.pool, app.unit, false, true).await;
    let cases: Vec<(&str, String)> = vec![
        (
            "client_reviewer",
            stored_key(
                &app,
                "Reviewer grant",
                ApiKeyGrant::BusinessUnit {
                    business_unit_id: app.unit,
                    role: BusinessUnitRole::ClientReviewer,
                },
                None,
            )
            .await,
        ),
        (
            "recruiter without unit",
            stored_key(
                &app,
                "Unit role without a unit",
                ApiKeyGrant::BusinessUnit {
                    business_unit_id: app.unit,
                    role: BusinessUnitRole::Recruiter,
                },
                Some(("recruiter", None)),
            )
            .await,
        ),
        (
            "admin with unit",
            stored_key(
                &app,
                "Admin with a unit",
                ApiKeyGrant::OrganizationAdmin,
                Some(("admin", Some(app.unit))),
            )
            .await,
        ),
    ];
    for (label, key) in &cases {
        assert_eq!(get_users_status(&app, key).await, 401, "{label}");
    }
    let created = app
        .send(
            "POST",
            "/v1/api-keys",
            Some(&app.owner_session),
            json!({ "name": "Control", "grant": { "role": "admin" } }),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let control = created.json["key"].as_str().unwrap();
    assert_eq!(get_users_status(&app, control).await, 200);
}
