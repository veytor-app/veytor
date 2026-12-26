//! A write refused inside its guarded transaction still records the API key's use (spec §7.1
//! step 4). The key's row stays locked until the refused transaction is rolled back, and the
//! use is recorded `SKIP LOCKED`, so the rollback must have finished first. A proxy between the
//! API's pool and PostgreSQL holds that `ROLLBACK` to force the order that loses the use.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::testing::{self, TestDatabase};
use axum::body::Body;
use axum::http::Request;
use common::team::{Org, assert_problem, org};
use common::{AuthApp, call, send};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use uuid::Uuid;

/// How long the `ROLLBACK` is held for an answer that does not wait for it. Such an answer
/// comes after the use is written, so releasing on its arrival loses the use; an answer that
/// does wait arrives only after this limit releases the `ROLLBACK`.
const BOUND: Duration = Duration::from_secs(2);

const REFUSALS: usize = 8;

/// Holds the next `ROLLBACK` that crosses it, until released.
#[derive(Default)]
struct Gate {
    armed: AtomicBool,
    held: Notify,
    release: Notify,
}

/// A pool on `test_db` whose statements cross `gate`.
async fn proxied_pool(test_db: &TestDatabase, gate: Arc<Gate>) -> PgPool {
    let url = test_db.url();
    // Without the query, so that no socket path takes the pool around the proxy.
    let url = url.split('?').next().expect("a database URL");
    let options: PgConnectOptions = url.parse().expect("a database URL");
    let upstream = (options.get_host().to_owned(), options.get_port());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    tokio::spawn(async move {
        loop {
            let (client, _) = listener.accept().await.expect("a client");
            let server = TcpStream::connect(upstream.clone())
                .await
                .expect("the database");
            let (mut from_client, mut to_client) = client.into_split();
            let (mut from_server, mut to_server) = server.into_split();
            let gate = Arc::clone(&gate);
            tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_client).await });
            tokio::spawn(async move {
                let mut buffer = [0u8; 16 * 1024];
                loop {
                    let read = from_client.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    if buffer[..read].windows(8).any(|w| w == b"ROLLBACK")
                        && gate.armed.swap(false, Ordering::SeqCst)
                    {
                        gate.held.notify_one();
                        gate.release.notified().await;
                    }
                    if to_server.write_all(&buffer[..read]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(
            options
                .host("127.0.0.1")
                .port(port)
                .ssl_mode(PgSslMode::Disable),
        )
        .await
        .expect("a pool through the proxy")
}

struct Refusal {
    method: &'static str,
    uri: String,
    body: Value,
    status: u16,
    problem: &'static str,
}

/// One refusal of each team and screening write a key can reach, decided inside the guarded
/// transaction. The messaging account writes are not here: no key holds `messaging.manage`,
/// and a session's activity write waits for a locked row instead of skipping it.
fn refusals(acme: &Org, member: Uuid, job: &str) -> [Refusal; REFUSALS] {
    let unknown = Uuid::new_v4();
    let stale = "0".repeat(64);
    let refusal = |method, uri, body, status, problem| Refusal {
        method,
        uri,
        body,
        status,
        problem,
    };
    [
        refusal(
            "PUT",
            format!("/v1/users/{member}/memberships?expected_access_version={stale}"),
            json!([]),
            409,
            "user-access-changed",
        ),
        refusal(
            "PATCH",
            format!("/v1/users/{member}"),
            json!({ "org_role": "member", "expected_access_version": stale }),
            409,
            "user-access-changed",
        ),
        refusal(
            "POST",
            format!("/v1/users/{unknown}/deactivate"),
            Value::Null,
            404,
            "not-found",
        ),
        refusal(
            "POST",
            format!("/v1/users/{unknown}/reactivate"),
            Value::Null,
            404,
            "not-found",
        ),
        refusal(
            "POST",
            "/v1/invitations".to_owned(),
            json!({
                "email": "m@example.com",
                "org_role": "member",
                "memberships": [{ "business_unit_id": acme.unit, "role": "interviewer" }],
            }),
            409,
            "conflict",
        ),
        refusal(
            "POST",
            format!("/v1/invitations/{unknown}/resend"),
            Value::Null,
            404,
            "not-found",
        ),
        refusal(
            "DELETE",
            format!("/v1/invitations/{unknown}"),
            Value::Null,
            404,
            "not-found",
        ),
        refusal(
            "PUT",
            format!(
                "/v1/business-units/{}/jobs/{job}/screening-questions",
                acme.unit
            ),
            json!({ "questions": [{
                "text": "Are you pregnant?",
                "criteria": [{ "text": "Names a concrete project" }],
            }] }),
            422,
            "validation-failed",
        ),
    ]
}

#[tokio::test]
async fn a_refused_write_records_the_use_however_late_its_rollback_is() {
    for index in 0..REFUSALS {
        let app = AuthApp::new().await;
        let acme = org(&app, "acme").await;
        let member =
            testing::insert_user(&app.pool, acme.id, "m@example.com", OrgRole::Member, None).await;
        testing::insert_membership(
            &app.pool,
            acme.id,
            member,
            acme.unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
        let created = call(
            &app.router,
            "POST",
            "/v1/api-keys",
            &acme.owner_token,
            Some(json!({ "name": "CI", "grant": { "role": "admin" } })),
        )
        .await;
        let key = created.json()["key"].as_str().expect("a key").to_owned();
        let job = call(
            &app.router,
            "POST",
            &format!("/v1/business-units/{}/jobs", acme.unit),
            &acme.owner_token,
            Some(json!({ "title": "Cook" })),
        )
        .await;
        let job = job.json()["id"].as_str().expect("a job").to_owned();
        let gate = Arc::new(Gate::default());
        let router = app.router_on(&proxied_pool(&app.test_db, Arc::clone(&gate)).await);
        let refusal = refusals(&acme, member.as_uuid(), &job)
            .into_iter()
            .nth(index)
            .expect("a refusal");
        let label = format!("{} {}", refusal.method, refusal.uri);
        let mut request = Request::builder()
            .method(refusal.method)
            .uri(&refusal.uri)
            .header("authorization", format!("Bearer {key}"));
        if !refusal.body.is_null() {
            request = request.header("content-type", "application/json");
        }
        let body = match refusal.body {
            Value::Null => Body::empty(),
            body => Body::from(body.to_string()),
        };
        let request = request.body(body).expect("a request");

        let keys = testing::snapshot(&app.pool, "api_keys").await;
        gate.armed.store(true, Ordering::SeqCst);
        let response = send(&router, request);
        tokio::pin!(response);
        tokio::select! {
            () = gate.held.notified() => {}
            _ = &mut response => panic!("{label}: answered without a rollback"),
        }
        let early = tokio::time::timeout(BOUND, &mut response).await;
        gate.release.notify_one();
        let response = match early {
            Ok(response) => response,
            Err(_) => response.await,
        };

        assert_problem(&response, refusal.status, refusal.problem);
        assert_ne!(
            testing::snapshot(&app.pool, "api_keys").await,
            keys,
            "{label}: the key's last use"
        );
    }
}
