//! A body that is refused after the session or key is accepted still counts as its activity
//! (spec `multi-tenant-workspaces.md` §7.1 step 4).

mod common;

use std::convert::Infallible;

use ats_core::auth::OrgRole;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tokio::sync::oneshot;
use uuid::Uuid;

use common::{AuthApp, TestResponse, start_time};

struct Fx {
    app: AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
}

/// One of the eight operations that take a JSON body, with a body of a wrong field type.
struct Operation {
    method: &'static str,
    uri: String,
    wrong_type: &'static str,
}

impl Fx {
    async fn new(slug: &str) -> Self {
        let app = AuthApp::new().await;
        let (org, unit) = testing::create_organization(&app.pool, slug).await;
        let owner =
            testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
        app.clock.set(later());
        Self {
            app,
            org,
            unit,
            owner,
        }
    }

    fn operations(&self) -> [Operation; 8] {
        let id = Uuid::new_v4();
        let unit = self.unit;
        let op = |method, uri: String, wrong_type| Operation {
            method,
            uri,
            wrong_type,
        };
        [
            op("POST", "/v1/invitations".into(), r#"{"email":5}"#),
            op(
                "POST",
                format!("/v1/invitations/{id}/resend"),
                r#"{"locale":"fr-FR"}"#,
            ),
            op(
                "PATCH",
                format!("/v1/users/{id}"),
                r#"{"org_role":"nobody"}"#,
            ),
            op("PUT", format!("/v1/users/{id}/memberships"), "5"),
            op(
                "POST",
                "/v1/messaging/accounts".into(),
                r#"{"kind":"pigeon"}"#,
            ),
            op(
                "PATCH",
                format!("/v1/messaging/accounts/{id}"),
                r#"{"display_name":5}"#,
            ),
            op(
                "PUT",
                format!("/v1/business-units/{unit}/jobs/{id}/screening-questions"),
                r#"{"questions":5}"#,
            ),
            op("POST", "/v1/api-keys".into(), r#"{"name":5}"#),
        ]
    }

    /// A session of `user` last active at the test clock's start, an hour ago.
    async fn session(&self, user: UserId) -> String {
        testing::insert_session(&self.app.pool, self.org, user, start_time())
            .await
            .cookie_value()
            .to_owned()
    }

    async fn send(
        &self,
        operation: &Operation,
        token: &str,
        content_type: &str,
        body: impl Into<Body>,
    ) -> TestResponse {
        let request = common::session_request(operation.method, &operation.uri, Some(token), None);
        self.send_body(request, content_type, body).await
    }

    async fn send_with_key(
        &self,
        operation: &Operation,
        key: &str,
        body: &'static str,
    ) -> TestResponse {
        let request = Request::builder()
            .method(operation.method)
            .uri(&operation.uri)
            .header("authorization", format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap();
        self.send_body(
            common::from_peer(request, common::PEER),
            "application/json",
            body,
        )
        .await
    }

    async fn send_body(
        &self,
        mut request: Request<Body>,
        content_type: &str,
        body: impl Into<Body>,
    ) -> TestResponse {
        request
            .headers_mut()
            .insert("content-type", content_type.parse().unwrap());
        *request.body_mut() = body.into();
        common::send(&self.app.router, request).await
    }

    /// A transaction scoped to the organization.
    async fn scoped(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    /// The last activity of the only session of `user`.
    async fn last_seen(&self, user: UserId) -> Timestamp {
        let mut tx = self.scoped().await;
        let seen: String = sqlx::query_scalar(
            "SELECT to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
             FROM sessions WHERE organization_id = $1 AND user_id = $2",
        )
        .bind(self.org.as_uuid())
        .bind(user.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        seen.parse().unwrap()
    }

    /// An organization-wide `admin` key: its ID and the key.
    async fn admin_key(&self) -> (Uuid, String) {
        let token = self.session(self.owner).await;
        let created = common::call(
            &self.app.router,
            "POST",
            "/v1/api-keys",
            &token,
            Some(json!({ "name": format!("Deploy {}", Uuid::new_v4().simple()), "grant": { "role": "admin" } })),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let body = created.json();
        (
            body["api_key"]["id"].as_str().unwrap().parse().unwrap(),
            body["key"].as_str().unwrap().to_owned(),
        )
    }

    async fn last_used(&self, key: Uuid) -> bool {
        let mut tx = self.scoped().await;
        let used: bool = sqlx::query_scalar(
            "SELECT last_used_at IS NOT NULL FROM api_keys
             WHERE organization_id = $1 AND id = $2",
        )
        .bind(self.org.as_uuid())
        .bind(key)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        used
    }

    async fn member(&self) -> UserId {
        testing::insert_user(
            &self.app.pool,
            self.org,
            "member@example.com",
            OrgRole::Member,
            None,
        )
        .await
    }
}

fn later() -> Timestamp {
    start_time()
        .checked_add(SignedDuration::from_hours(1))
        .unwrap()
}

#[tokio::test]
async fn a_body_that_is_not_json_or_has_a_wrong_type_is_the_sessions_activity() {
    let fx = Fx::new("refused-session").await;
    for (index, operation) in fx.operations().iter().enumerate() {
        for (case, body, status, slug) in [
            ("syntax", "]", 400, "malformed-request"),
            ("type", operation.wrong_type, 422, "validation-failed"),
        ] {
            let user = testing::insert_user(
                &fx.app.pool,
                fx.org,
                &format!("{case}-{index}@example.com"),
                OrgRole::Owner,
                None,
            )
            .await;
            let token = fx.session(user).await;
            let response = fx.send(operation, &token, "application/json", body).await;
            let at = format!("{} {} {case}", operation.method, operation.uri);
            assert_eq!(response.status, status, "{at}: {}", response.text);
            assert!(response.text.contains(slug), "{at}: {}", response.text);
            assert_eq!(fx.last_seen(user).await, later(), "{at}");
        }
    }
}

#[tokio::test]
async fn a_body_too_large_or_of_another_media_type_is_the_sessions_activity() {
    let fx = Fx::new("refused-media").await;
    let [create_invitation, ..] = fx.operations();
    for (case, content_type, body, status) in [
        ("large", "application/json", " ".repeat(8 << 20), 413),
        ("media", "text/plain", "{}".to_owned(), 415),
    ] {
        let user = testing::insert_user(
            &fx.app.pool,
            fx.org,
            &format!("{case}@example.com"),
            OrgRole::Owner,
            None,
        )
        .await;
        let token = fx.session(user).await;
        let response = fx
            .send(&create_invitation, &token, content_type, body)
            .await;
        assert_eq!(response.status, status, "{case}: {}", response.text);
        assert_eq!(fx.last_seen(user).await, later(), "{case}");
    }
}

#[tokio::test]
async fn a_refused_body_is_the_keys_use() {
    let fx = Fx::new("refused-key").await;
    let [create_invitation, ..] = fx.operations();
    for (body, status) in [("{", 400), (create_invitation.wrong_type, 422)] {
        let (id, key) = fx.admin_key().await;
        let response = fx.send_with_key(&create_invitation, &key, body).await;
        assert_eq!(response.status, status, "{}", response.text);
        assert!(fx.last_used(id).await, "{status}");
    }
}

#[tokio::test]
async fn a_revoked_or_expired_session_with_a_bad_body_is_401_and_records_nothing() {
    let fx = Fx::new("refused-dead").await;
    let [create_invitation, .., create_api_key] = fx.operations();
    for (case, change) in [
        ("revoked", "revoked_at = now()"),
        (
            "expired",
            "idle_expires_at = TIMESTAMPTZ '2026-11-30T10:30:00Z'",
        ),
    ] {
        let user = testing::insert_user(
            &fx.app.pool,
            fx.org,
            &format!("{case}@example.com"),
            OrgRole::Owner,
            None,
        )
        .await;
        let token = fx.session(user).await;
        let mut tx = fx.scoped().await;
        sqlx::query(&format!(
            "UPDATE sessions SET {change} WHERE organization_id = $1 AND user_id = $2"
        ))
        .bind(fx.org.as_uuid())
        .bind(user.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        for operation in [&create_invitation, &create_api_key] {
            let response = fx.send(operation, &token, "application/json", "{").await;
            assert_eq!(response.status, 401, "{case}: {}", response.text);
            assert_eq!(fx.last_seen(user).await, start_time(), "{case}");
        }
    }
}

#[tokio::test]
async fn a_bad_body_is_refused_before_a_missing_permission() {
    let fx = Fx::new("refused-order").await;
    let member = fx.member().await;
    let token = fx.session(member).await;
    let [create_invitation, ..] = fx.operations();
    let response = fx
        .send(&create_invitation, &token, "application/json", "{")
        .await;
    assert_eq!(response.status, 400, "{}", response.text);
    assert_eq!(fx.last_seen(member).await, later());
}

/// A session that ends while its body is still being uploaded: the refused body keeps its own
/// answer, and the guarded write records nothing and restores nothing.
#[tokio::test]
async fn a_session_that_ends_during_the_upload_records_nothing() {
    let fx = Fx::new("refused-upload").await;
    let [create_invitation, .., create_api_key] = fx.operations();
    for (index, operation) in [create_invitation, create_api_key].iter().enumerate() {
        for case in ["revoked", "expired"] {
            fx.app.clock.set(later());
            let user = testing::insert_user(
                &fx.app.pool,
                fx.org,
                &format!("{case}-{index}@example.com"),
                OrgRole::Owner,
                None,
            )
            .await;
            let token = fx.session(user).await;

            // The body is first read once the headers were accepted.
            let (reading, started) = oneshot::channel();
            let (finish, finished) = oneshot::channel::<()>();
            let body = Body::from_stream(futures_util::stream::once(async move {
                reading.send(()).unwrap();
                finished.await.unwrap();
                Ok::<_, Infallible>("{")
            }));
            let upload = fx.send(operation, &token, "application/json", body);
            let end_session = async {
                started.await.unwrap();
                if case == "revoked" {
                    let mut tx = fx.scoped().await;
                    sqlx::query(
                        "UPDATE sessions SET revoked_at = now()
                         WHERE organization_id = $1 AND user_id = $2",
                    )
                    .bind(fx.org.as_uuid())
                    .bind(user.as_uuid())
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                } else {
                    fx.app.clock.set(
                        start_time()
                            .checked_add(SignedDuration::from_hours(24 * 365))
                            .unwrap(),
                    );
                }
                let ended = testing::snapshot(&fx.app.pool, "sessions").await;
                finish.send(()).unwrap();
                ended
            };
            let (response, ended) = tokio::join!(upload, end_session);

            let at = format!("{} {case}", operation.uri);
            assert_eq!(response.status, 400, "{at}: {}", response.text);
            assert_eq!(
                testing::snapshot(&fx.app.pool, "sessions").await,
                ended,
                "{at}"
            );
        }
    }
}
