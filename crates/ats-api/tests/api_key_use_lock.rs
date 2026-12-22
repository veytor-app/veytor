//! A key's usage write never waits on a busy `api_keys` row (ATS-001 S8a2 follow-up): a
//! request the key authenticates answers without waiting for a transaction that holds the
//! key's row, holds no pooled connection meanwhile, and the next due request records the
//! use exactly once (spec section 11, S8a item 11).

mod common;

use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::auth::OrgRole;
use ats_core::testing;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgPool};

use common::{AuthApp, ORIGIN, TestResponse, call, from_peer, send, session_for};

const BOUND: Duration = Duration::from_secs(10);

/// A router over a pool of `connections` connections to the app's database.
async fn router_with_pool(app: &AuthApp, connections: u32) -> (Router, PgPool) {
    let pool = PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(BOUND)
        .connect_with((*app.pool.connect_options()).clone())
        .await
        .expect("connect the small pool");
    let state = AppState::new(pool.clone(), ats_core::testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: ats_core::auth::SessionSettings::default(),
            trusted_proxies: Vec::new(),
        });
    (ats_api::app::router(state, LayerConfig::default()), pool)
}

async fn get_me(
    router: &Router,
    authorization: Option<String>,
    cookie: Option<String>,
) -> TestResponse {
    let mut builder = Request::builder().method("GET").uri("/v1/me");
    if let Some(authorization) = authorization {
        builder = builder.header("authorization", authorization);
    }
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let request = builder.body(Body::empty()).unwrap();
    send(router, from_peer(request, common::PEER)).await
}

struct Fixture {
    organization: ats_core::ids::OrganizationId,
    key_id: uuid::Uuid,
    key: String,
    owner_cookie: String,
}

async fn fixture(app: &AuthApp, slug: &str) -> Fixture {
    let (organization, _) = testing::create_organization(&app.pool, slug).await;
    let owner = testing::insert_user(
        &app.pool,
        organization,
        &format!("owner@{slug}.example"),
        OrgRole::Owner,
        None,
    )
    .await;
    let token = session_for(&app.pool, organization, owner).await;
    let response = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &token,
        Some(json!({ "name": "Lock key", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let body = response.json();
    Fixture {
        organization,
        key_id: body["api_key"]["id"].as_str().unwrap().parse().unwrap(),
        key: body["key"].as_str().unwrap().to_owned(),
        owner_cookie: format!("__Host-talvoro_session={token}"),
    }
}

async fn updates(pool: &PgPool, id: uuid::Uuid) -> i32 {
    sqlx::query_scalar("SELECT updates FROM key_use_counts WHERE api_key_id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .unwrap()
        .unwrap_or(0)
}

async fn count_updates(pool: &PgPool) {
    sqlx::raw_sql(
        "CREATE TABLE key_use_counts (api_key_id uuid PRIMARY KEY, updates integer NOT NULL);
        CREATE FUNCTION count_key_use() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO key_use_counts VALUES (NEW.id, 1)
            ON CONFLICT (api_key_id) DO UPDATE SET updates = key_use_counts.updates + 1;
            RETURN NEW;
        END;
        $$;
        CREATE TRIGGER count_key_use AFTER UPDATE OF last_used_at ON api_keys
        FOR EACH ROW EXECUTE FUNCTION count_key_use();",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn last_used_is_set(
    pool: &PgPool,
    organization: ats_core::ids::OrganizationId,
    id: uuid::Uuid,
) -> bool {
    let mut tx = testing::tenant_tx(pool, organization).await;
    let key = ats_core::repo::api_keys::get(&mut tx, ats_core::ids::ApiKeyId::from_uuid(id))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    key.last_used_at.is_some()
}

#[tokio::test]
async fn a_busy_key_row_never_holds_a_request_or_a_connection() {
    let app = AuthApp::new().await;
    count_updates(&app.pool).await;
    let fx = fixture(&app, "acme-busy-key").await;
    let (router, small) = router_with_pool(&app, 2).await;

    // A transaction holds the key's row, as a revocation does, and writes nothing.
    let mut connection = app.pool.acquire().await.unwrap();
    let mut holder = connection.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(fx.organization.to_string())
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM api_keys WHERE id = $1 FOR UPDATE")
        .bind(fx.key_id)
        .fetch_all(&mut *holder)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();

    // More due requests than the pool has connections, and an unrelated session request:
    // all complete while the row is held.
    let mut requests = Vec::new();
    for _ in 0..4 {
        let router = router.clone();
        let key = format!("Bearer {}", fx.key);
        requests.push(tokio::spawn(async move {
            get_me(&router, Some(key), None).await
        }));
    }
    for request in requests {
        let response = tokio::time::timeout(BOUND, request)
            .await
            .expect("a key request does not wait for the held row")
            .unwrap();
        assert_eq!(response.status, 200, "{}", response.text);
    }
    let unrelated =
        tokio::time::timeout(BOUND, get_me(&router, None, Some(fx.owner_cookie.clone())))
            .await
            .expect("an unrelated request is not starved of connections");
    assert_eq!(unrelated.status, 200, "{}", unrelated.text);

    // Nobody waits on the holder, and nothing was recorded.
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
    )
    .bind(pid)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert!(!waiting, "no backend waits on the held key row");
    holder.commit().await.unwrap();
    assert!(!last_used_is_set(&app.pool, fx.organization, fx.key_id).await);
    assert_eq!(updates(&app.pool, fx.key_id).await, 0);

    // After release, concurrent due requests write the use exactly once.
    let mut requests = Vec::new();
    for _ in 0..4 {
        let router = router.clone();
        let key = format!("Bearer {}", fx.key);
        requests.push(tokio::spawn(async move {
            get_me(&router, Some(key), None).await
        }));
    }
    for request in requests {
        let response = tokio::time::timeout(BOUND, request).await.unwrap().unwrap();
        assert_eq!(response.status, 200, "{}", response.text);
    }
    assert!(last_used_is_set(&app.pool, fx.organization, fx.key_id).await);
    assert_eq!(updates(&app.pool, fx.key_id).await, 1);
    small.close().await;
}

#[tokio::test]
async fn a_failed_usage_write_never_fails_the_request() {
    let app = AuthApp::new().await;
    let fx = fixture(&app, "acme-failing-use").await;
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_key_use() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'usage write refused'; END; $$;
        CREATE TRIGGER refuse_key_use BEFORE UPDATE OF last_used_at ON api_keys
        FOR EACH ROW EXECUTE FUNCTION refuse_key_use();",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    let response = get_me(&app.router, Some(format!("Bearer {}", fx.key)), None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(!last_used_is_set(&app.pool, fx.organization, fx.key_id).await);
}
