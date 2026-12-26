//! Session-only API key management (spec §7.7).

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call, session_for};

struct Org {
    id: OrganizationId,
    unit: BusinessUnitId,
    other_unit: BusinessUnitId,
    owner: UserId,
    owner_token: String,
}

async fn org(app: &AuthApp, slug: &str) -> Org {
    let (id, unit) = testing::create_organization(&app.pool, slug).await;
    let other_unit = testing::create_business_unit(&app.pool, id, "Other unit").await;
    let owner = testing::insert_user(
        &app.pool,
        id,
        &format!("owner@{slug}.example"),
        OrgRole::Owner,
        None,
    )
    .await;
    let owner_token = session_for(&app.pool, id, owner).await;
    Org {
        id,
        unit,
        other_unit,
        owner,
        owner_token,
    }
}

async fn create(app: &AuthApp, token: &str, body: Value) -> TestResponse {
    call(&app.router, "POST", "/v1/api-keys", token, Some(body)).await
}

/// Creates a key through the API and returns its ID and full key.
async fn created(app: &AuthApp, token: &str, body: Value) -> (String, String) {
    let response = create(app, token, body).await;
    assert_eq!(response.status, 201, "{}", response.text);
    let json = response.json();
    (
        json["api_key"]["id"].as_str().unwrap().to_owned(),
        json["key"].as_str().unwrap().to_owned(),
    )
}
fn shaped(key: &str) -> bool {
    let lower32 = |s: &str| s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'));
    key.strip_prefix("tlv_")
        .and_then(|rest| rest.split_once('_'))
        .is_some_and(|(id, secret)| {
            id.len() == 16 && secret.len() == 52 && lower32(id) && lower32(secret)
        })
}

#[tokio::test]
async fn a_created_key_is_shown_once() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-keys").await;

    let response = create(
        &app,
        &acme.owner_token,
        json!({ "name": "  CI pipeline ", "grant": { "role": "admin" } }),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    assert_eq!(response.headers["cache-control"], "no-store");
    let body = response.json();
    let key = body["key"].as_str().unwrap();
    assert!(shaped(key));
    let key_id = &key[4..20];
    let api_key = &body["api_key"];
    assert_eq!(api_key["name"], "CI pipeline");
    assert_eq!(api_key["display_prefix"], format!("tlv_{key_id}"));
    assert_eq!(
        api_key["grant"],
        json!({ "role": "admin", "business_unit_id": null })
    );
    assert_eq!(api_key["created_by"], acme.owner.to_string());
    assert_eq!(api_key["last_used_at"], Value::Null);
    assert_eq!(api_key["revoked_at"], Value::Null);

    // The list shows the key's prefix and never the key or its secret.
    let list = call(&app.router, "GET", "/v1/api-keys", &acme.owner_token, None).await;
    assert_eq!(list.status, 200, "{}", list.text);
    assert!(!list.text.contains(key));
    assert!(!list.text.contains(&key[21..]));
    let listed = &list.json()["api_keys"][0];
    assert_eq!(listed["display_prefix"], api_key["display_prefix"]);
    assert_eq!(listed["last_used_at"], Value::Null);
    assert!(listed.get("key").is_none());
}

#[tokio::test]
async fn creation_checks_ids_then_permission_then_input_then_names() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-create").await;
    let globex = org(&app, "globex-create").await;
    let member = testing::insert_user(
        &app.pool,
        acme.id,
        "member@acme-create.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        member,
        acme.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let member_token = session_for(&app.pool, acme.id, member).await;

    // Another organization's unit, or none at all: `404`, whoever asks.
    for token in [&acme.owner_token, &member_token] {
        for unit in [globex.unit.to_string(), uuid::Uuid::new_v4().to_string()] {
            let response = create(
                &app,
                token,
                json!({ "name": "X", "grant": { "role": "recruiter", "business_unit_id": unit } }),
            )
            .await;
            assert_eq!(response.status, 404, "{}", response.text);
        }
    }
    // A member: `403`, for every operation.
    let response = create(
        &app,
        &member_token,
        json!({ "name": "X", "grant": { "role": "admin" } }),
    )
    .await;
    assert_eq!(response.status, 403);
    assert_eq!(
        call(&app.router, "GET", "/v1/api-keys", &member_token, None)
            .await
            .status,
        403
    );
    // Validation, with stable codes.
    let codes = |response: &TestResponse| -> Vec<String> {
        assert_eq!(response.status, 422, "{}", response.text);
        response.json()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["code"].as_str().map(str::to_owned))
            .collect()
    };
    let response = create(
        &app,
        &acme.owner_token,
        json!({
            "name": " ",
            "grant": { "role": "admin", "business_unit_id": acme.unit },
            "expires_at": "2026-11-30T09:00:00Z",
        }),
    )
    .await;
    assert_eq!(
        codes(&response),
        [
            "name.invalid_length",
            "grant.business_unit_id.not_allowed",
            "expires_at.in_past"
        ]
    );
    let response = create(
        &app,
        &acme.owner_token,
        json!({ "name": "x".repeat(81), "grant": { "role": "interviewer" }, "expires_at": "soon" }),
    )
    .await;
    assert_eq!(
        codes(&response),
        [
            "name.invalid_length",
            "grant.business_unit_id.required",
            "expires_at.invalid"
        ]
    );
    testing::set_business_unit_state(&app.pool, acme.other_unit, true, false).await;
    let response = create(
        &app,
        &acme.owner_token,
        json!({
            "name": "Archived",
            "grant": { "role": "recruiter", "business_unit_id": acme.other_unit },
        }),
    )
    .await;
    assert_eq!(codes(&response), ["grant.archived_unit"]);
    let response = create(
        &app,
        &acme.owner_token,
        json!({ "name": "Extra", "grant": { "role": "admin" }, "secret": "mine" }),
    )
    .await;
    assert_eq!(response.status, 422, "{}", response.text);

    // Names are unique among keys that are not revoked.
    let (first, _) = created(
        &app,
        &acme.owner_token,
        json!({ "name": "Nightly", "grant": { "role": "admin" } }),
    )
    .await;
    let duplicate = create(
        &app,
        &acme.owner_token,
        json!({ "name": " Nightly", "grant": { "role": "admin" } }),
    )
    .await;
    assert_eq!(duplicate.status, 409, "{}", duplicate.text);
    assert_eq!(duplicate.json()["type"], "urn:talvoro:problem:conflict");
    // Another organization may use the name, and so may this one after a revocation.
    created(
        &app,
        &globex.owner_token,
        json!({ "name": "Nightly", "grant": { "role": "admin" } }),
    )
    .await;
    call(
        &app.router,
        "DELETE",
        &format!("/v1/api-keys/{first}"),
        &acme.owner_token,
        None,
    )
    .await;
    created(
        &app,
        &acme.owner_token,
        json!({ "name": "Nightly", "grant": { "role": "admin" } }),
    )
    .await;
}

#[tokio::test]
async fn creation_rejects_unsupported_key_grants() {
    let app = AuthApp::new().await;
    let acme = org(&app, "unsupported-keys").await;
    testing::set_business_unit_state(&app.pool, acme.unit, false, true).await;
    for role in ["client_reviewer", "owner", "member", "unknown"] {
        let response = create(
            &app,
            &acme.owner_token,
            json!({ "name": "Unsupported", "grant": { "role": role, "business_unit_id": acme.unit } }),
        ).await;
        assert_eq!(response.status, 422, "{role}");
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:validation-failed"
        );
    }
    assert!(testing::snapshot(&app.pool, "api_keys").await.is_empty());
}

#[derive(Clone, Copy, Debug)]
enum Write {
    Issue,
    Revoke,
}

impl Write {
    const BOTH: [Self; 2] = [Self::Issue, Self::Revoke];

    async fn send(self, app: &AuthApp, cookie: &str, existing: &str) -> TestResponse {
        match self {
            Self::Issue => {
                create(
                    app,
                    cookie,
                    json!({ "name": "New key", "grant": { "role": "admin" } }),
                )
                .await
            }
            Self::Revoke => {
                call(
                    &app.router,
                    "DELETE",
                    &format!("/v1/api-keys/{existing}"),
                    cookie,
                    None,
                )
                .await
            }
        }
    }
}

async fn unchanged(app: &AuthApp, org: &Org, key: &str) {
    let list = call(&app.router, "GET", "/v1/api-keys", &org.owner_token, None).await;
    let body = list.json();
    let keys = body["api_keys"].as_array().expect("API keys list");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["id"], key);
    assert_eq!(keys[0]["revoked_at"], Value::Null);
}

#[derive(Clone, Copy, Debug)]
enum SessionChange {
    ResetPassword,
    Deactivate,
    ChangePassword,
    SignOut,
    Demote,
}

#[tokio::test]
async fn key_writes_require_the_committed_session_and_permission() {
    use ats_core::auth::UserStatus;
    use ats_core::auth::sessions;
    use ats_core::repo;
    use std::time::Duration;

    let app = AuthApp::with_repeatable_read(None).await;
    let logs = common::CapturedLogs::default();
    let _logs_guard = logs.install();
    for write in Write::BOTH {
        for change in [
            SessionChange::ResetPassword,
            SessionChange::Deactivate,
            SessionChange::ChangePassword,
            SessionChange::SignOut,
            SessionChange::Demote,
        ] {
            for concurrent in [false, true] {
                app.clock.set(common::start_time());
                let slug = format!("key-change-{}", uuid::Uuid::new_v4().simple());
                let org = org(&app, &slug).await;
                let (id, _) = created(
                    &app,
                    &org.owner_token,
                    json!({
                        "name": "Existing key", "grant": { "role": "admin" }
                    }),
                )
                .await;
                let user = testing::insert_user(
                    &app.pool,
                    org.id,
                    &format!("admin@{slug}.example"),
                    OrgRole::Admin,
                    None,
                )
                .await;
                let now = common::start_time();
                let token = testing::insert_session(&app.pool, org.id, user, now).await;
                let caller = sessions::resolve(&app.pool, &token, now)
                    .await
                    .unwrap()
                    .unwrap()
                    .0;
                let mut tx = testing::tenant_tx(&app.pool, org.id).await;
                let pid = testing::backend_pid(&mut tx).await;
                match change {
                    SessionChange::ResetPassword | SessionChange::ChangePassword => {
                        let keep = if matches!(change, SessionChange::ChangePassword) {
                            let other = testing::insert_session(&app.pool, org.id, user, now).await;
                            Some(
                                sessions::resolve(&app.pool, &other, now)
                                    .await
                                    .unwrap()
                                    .unwrap()
                                    .0
                                    .session_id(),
                            )
                        } else {
                            None
                        };
                        // These are the same user and session writes that bracket the credential change.
                        assert!(
                            repo::users::set_password_hash(&mut tx, user, "changed-fixture-hash")
                                .await
                                .unwrap()
                        );
                        assert_eq!(
                            repo::sessions::revoke_for_user(&mut tx, user, keep, now)
                                .await
                                .unwrap(),
                            1
                        );
                    }
                    SessionChange::Deactivate => {
                        repo::organizations::lock(&mut tx).await.unwrap();
                        assert!(
                            repo::users::set_status(&mut tx, user, UserStatus::Deactivated)
                                .await
                                .unwrap()
                        );
                        assert_eq!(
                            repo::sessions::revoke_for_user(&mut tx, user, None, now)
                                .await
                                .unwrap(),
                            1
                        );
                    }
                    SessionChange::SignOut => {
                        assert!(
                            repo::sessions::revoke(&mut tx, caller.session_id(), now)
                                .await
                                .unwrap()
                        );
                    }
                    SessionChange::Demote => {
                        repo::organizations::lock(&mut tx).await.unwrap();
                        assert!(
                            repo::users::update(&mut tx, user, "Member", OrgRole::Member)
                                .await
                                .unwrap()
                                .is_some()
                        );
                    }
                }
                app.clock.advance(Duration::from_secs(120));
                let before = logs.contents().len();
                let response = if concurrent {
                    let release = async {
                        testing::until_someone_waits_on(&app.pool, pid).await;
                        tx.commit().await.unwrap();
                    };
                    let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                        tokio::join!(write.send(&app, token.cookie_value(), &id), release)
                    })
                    .await
                    .expect("the request must rendezvous at the competing transaction");
                    response
                } else {
                    tx.commit().await.unwrap();
                    write.send(&app, token.cookie_value(), &id).await
                };
                let expected = if matches!(change, SessionChange::Demote) {
                    403
                } else {
                    401
                };
                assert_eq!(
                    response.status, expected,
                    "{write:?} after {change:?}, concurrent={concurrent}"
                );
                assert!(response.json().get("key").is_none());
                unchanged(&app, &org, &id).await;
                let events = logs.contents();
                assert!(!events[before..].contains("api_key.created"));
                assert!(!events[before..].contains("api_key.revoked"));
            }
        }
    }
}

#[tokio::test]
async fn key_writes_check_session_expiry_after_all_locks() {
    use ats_core::auth::sessions;
    use ats_core::ids::ApiKeyId;
    use ats_core::repo;
    use std::time::Duration;

    let app = AuthApp::with_repeatable_read(None).await;
    let logs = common::CapturedLogs::default();
    let _logs_guard = logs.install();
    let start = common::start_time();
    for write in Write::BOTH {
        for absolute in [false, true] {
            for lock in ["none", "organization", "last"] {
                app.clock.set(start);
                let slug = format!("key-expiry-{}", uuid::Uuid::new_v4().simple());
                let org = org(&app, &slug).await;
                let user = testing::insert_user(
                    &app.pool,
                    org.id,
                    &format!("admin@{slug}.example"),
                    OrgRole::Admin,
                    None,
                )
                .await;
                let (id, _) = created(
                    &app,
                    &org.owner_token,
                    json!({
                        "name": "Existing key", "grant": { "role": "admin" }
                    }),
                )
                .await;
                let token = testing::insert_session(&app.pool, org.id, user, start).await;
                let caller = sessions::resolve(&app.pool, &token, start)
                    .await
                    .unwrap()
                    .unwrap()
                    .0;
                let mut tx = testing::tenant_tx(&app.pool, org.id).await;
                let times = repo::sessions::lock_times(&mut tx, caller.session_id())
                    .await
                    .unwrap()
                    .unwrap();
                let expiry = if absolute {
                    times.absolute_expires_at
                } else {
                    times.idle_expires_at
                };
                let mut expected = times;
                if absolute {
                    repo::sessions::extend_forward(
                        &mut tx,
                        caller.session_id(),
                        times.last_seen_at,
                        expiry,
                    )
                    .await
                    .unwrap();
                    expected.idle_expires_at = expiry;
                }
                tx.commit().await.unwrap();
                let mut tx = testing::tenant_tx(&app.pool, org.id).await;
                match (lock, write) {
                    ("organization", _) => repo::organizations::lock(&mut tx).await.unwrap(),
                    ("last", Write::Issue) => {
                        repo::sessions::lock_times(&mut tx, caller.session_id())
                            .await
                            .unwrap()
                            .unwrap();
                    }
                    ("last", Write::Revoke) => {
                        repo::api_keys::lock(&mut tx, ApiKeyId::from_uuid(id.parse().unwrap()))
                            .await
                            .unwrap()
                            .unwrap();
                    }
                    _ => {}
                }
                app.clock.set(
                    expiry
                        .checked_sub(jiff::SignedDuration::from_secs(1))
                        .unwrap(),
                );
                let before = logs.contents().len();
                let response = if lock == "none" {
                    tx.commit().await.unwrap();
                    app.clock.set(expiry);
                    write.send(&app, token.cookie_value(), &id).await
                } else {
                    let pid = testing::backend_pid(&mut tx).await;
                    let release = async {
                        testing::until_someone_waits_on(&app.pool, pid).await;
                        app.clock.set(expiry);
                        tx.commit().await.unwrap();
                    };
                    let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                        tokio::join!(write.send(&app, token.cookie_value(), &id), release)
                    })
                    .await
                    .expect("the request must wait on the held lock");
                    response
                };
                assert_eq!(
                    response.status, 401,
                    "{write:?}, absolute={absolute}, lock={lock}"
                );
                assert!(response.json().get("key").is_none());
                let mut read = testing::tenant_tx(&app.pool, org.id).await;
                assert_eq!(
                    repo::sessions::lock_times(&mut read, caller.session_id())
                        .await
                        .unwrap(),
                    Some(expected),
                );
                read.commit().await.unwrap();
                app.clock.set(start);
                unchanged(&app, &org, &id).await;
                let events = logs.contents();
                assert!(!events[before..].contains("api_key.created"));
                assert!(!events[before..].contains("api_key.revoked"));
            }
        }
    }
}

#[tokio::test]
async fn denied_key_writes_do_not_wait_and_authorized_writes_time_out() {
    use ats_core::auth::sessions;
    use ats_core::repo;
    use std::time::Duration;

    let app = AuthApp::with_repeatable_read(None).await;
    let logs = common::CapturedLogs::default();
    let _logs_guard = logs.install();
    let org = org(&app, "key-timeouts").await;
    let user = testing::insert_user(
        &app.pool,
        org.id,
        "admin@key-timeouts.example",
        OrgRole::Admin,
        None,
    )
    .await;
    let token = testing::insert_session(&app.pool, org.id, user, common::start_time()).await;
    let caller = sessions::resolve(&app.pool, &token, common::start_time())
        .await
        .unwrap()
        .unwrap()
        .0;
    let member = testing::insert_user(
        &app.pool,
        org.id,
        "member@key-timeouts.example",
        OrgRole::Member,
        None,
    )
    .await;
    let member = session_for(&app.pool, org.id, member).await;
    let (id, _) = created(
        &app,
        &org.owner_token,
        json!({
            "name": "Existing key", "grant": { "role": "admin" }
        }),
    )
    .await;
    let before = logs.contents().len();
    // An extension is due, so a recorded refusal would move the session.
    app.clock.advance(Duration::from_secs(120));
    for write in Write::BOTH {
        for organization_lock in [false, true] {
            let mut tx = testing::tenant_tx(&app.pool, org.id).await;
            if organization_lock {
                repo::organizations::lock(&mut tx).await.unwrap();
                let denied =
                    tokio::time::timeout(Duration::from_secs(1), write.send(&app, &member, &id))
                        .await
                        .expect("a denied request must return while the organization is locked");
                assert_eq!(denied.status, 403);
            } else {
                repo::sessions::lock_times(&mut tx, caller.session_id())
                    .await
                    .unwrap()
                    .unwrap();
            }
            let pid = testing::backend_pid(&mut tx).await;
            let (response, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(
                    write.send(&app, token.cookie_value(), &id),
                    testing::until_someone_waits_on(&app.pool, pid),
                )
            })
            .await
            .expect("the request observed waiting on the held lock must time out");
            assert_eq!(
                response.status, 503,
                "{write:?}, organization_lock={organization_lock}"
            );
            assert_eq!(response.headers["retry-after"], "2");
            tx.commit().await.unwrap();
            let mut read = testing::tenant_tx(&app.pool, org.id).await;
            let times = repo::sessions::lock_times(&mut read, caller.session_id())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(times.last_seen_at, common::start_time(), "{write:?}");
            read.commit().await.unwrap();
            unchanged(&app, &org, &id).await;
        }
    }
    let events = logs.contents();
    assert!(!events[before..].contains("api_key.created"));
    assert!(!events[before..].contains("api_key.revoked"));
}

#[tokio::test]
async fn issuance_sees_a_unit_archived_after_the_guarded_transaction_began() {
    use ats_core::repo;
    use std::time::Duration;

    let app = AuthApp::with_repeatable_read(None).await;
    let isolation: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(isolation, "repeatable read");
    let org = org(&app, "key-archive").await;
    let mut tx = testing::tenant_tx(&app.pool, org.id).await;
    repo::organizations::lock(&mut tx).await.unwrap();
    let pid = testing::backend_pid(&mut tx).await;
    let request = || {
        create(
            &app,
            &org.owner_token,
            json!({
                "name": "Unit key", "grant": { "role": "recruiter", "business_unit_id": org.unit }
            }),
        )
    };
    let archive = async {
        testing::until_someone_waits_on(&app.pool, pid).await;
        assert!(
            repo::business_units::archive(&mut tx, org.unit, common::start_time())
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    };
    let (racing, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(request(), archive)
    })
    .await
    .expect("issuance waited for the organization lock");
    let already_archived = request().await;
    for response in [racing, already_archived] {
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(response.json()["errors"][0]["code"], "grant.archived_unit");
    }
    assert!(testing::snapshot(&app.pool, "api_keys").await.is_empty());
}

#[tokio::test]
async fn revocation_is_idempotent_and_management_logs_exclude_key_secrets() {
    let app = AuthApp::new().await;
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let org = org(&app, "key-logs").await;
    let (id, secret) = created(
        &app,
        &org.owner_token,
        json!({
            "name": "Sensitive integration name", "grant": { "role": "admin" }
        }),
    )
    .await;
    for _ in 0..2 {
        let response = Write::Revoke.send(&app, &org.owner_token, &id).await;
        assert_eq!(response.status, 204);
    }
    let list = call(&app.router, "GET", "/v1/api-keys", &org.owner_token, None).await;
    assert!(!list.text.contains(&secret[21..]));
    assert!(list.json()["api_keys"][0]["revoked_at"].is_string());
    let logs = logs.contents();
    assert_eq!(logs.matches("api_key.created").count(), 1);
    assert_eq!(logs.matches("api_key.revoked").count(), 1);
    assert!(!logs.contains("Sensitive integration name"));
    assert!(!logs.contains(&secret[21..]));
}

#[tokio::test]
async fn account_recovery_and_sign_in_proceed_while_the_revocation_waits_for_its_key() {
    use ats_core::email::RecordingEmailSender;
    use ats_core::ids::ApiKeyId;
    use ats_core::repo;
    use common::team::{OWNER_EMAIL, OWNER_PASSWORD, public_post, recorded_token};
    use std::{sync::Arc, time::Duration};

    let mail = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_repeatable_read(Some(mail.clone())).await;
    let org = common::team::org(&app, "key-recovery").await;
    let (id, _) = created(
        &app,
        &org.owner_token,
        json!({
            "name": "Existing key", "grant": { "role": "admin" }
        }),
    )
    .await;
    let mut tx = testing::tenant_tx(&app.pool, org.id).await;
    repo::api_keys::lock(&mut tx, ApiKeyId::from_uuid(id.parse().unwrap()))
        .await
        .unwrap()
        .unwrap();
    let pid = testing::backend_pid(&mut tx).await;
    let recover = async {
        testing::until_someone_waits_on(&app.pool, pid).await;
        // These must complete while the key row is locked and revocation owns the organization lock.
        let reset = public_post(
            &app,
            "/v1/auth/password-reset",
            json!({ "organization_slug": org.slug, "email": OWNER_EMAIL }),
        )
        .await;
        assert_eq!(reset.status, 202);
        app.background.idle().await;
        let token = recorded_token(&mail, "/auth/reset-password");
        let sign_in = common::sign_in(&app.router, &org.slug, OWNER_EMAIL, OWNER_PASSWORD).await;
        assert_eq!(sign_in.status, 200);
        let confirm = public_post(
            &app,
            "/v1/auth/password-reset/confirm",
            json!({ "token": token, "new_password": "new long password for test" }),
        )
        .await;
        assert_eq!(confirm.status, 204);
        tx.commit().await.unwrap();
    };
    let (revocation, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(Write::Revoke.send(&app, &org.owner_token, &id), recover)
    })
    .await
    .expect("account recovery and sign-in must finish before the key lock is released");
    assert_eq!(revocation.status, 401);
    let new_session = session_for(&app.pool, org.id, org.owner).await;
    let listed = call(&app.router, "GET", "/v1/api-keys", &new_session, None)
        .await
        .json();
    assert_eq!(listed["api_keys"][0]["revoked_at"], Value::Null);
}

#[tokio::test]
async fn a_successful_write_records_activity_once_after_the_final_check() {
    use ats_core::{ai::Clock, auth::sessions, ids::ApiKeyId, repo};
    use std::time::Duration;

    let app = AuthApp::with_repeatable_read(None).await;
    sqlx::raw_sql(
        "CREATE TABLE session_activity_counts (session_id uuid PRIMARY KEY, updates integer NOT NULL);
        CREATE FUNCTION count_session_activity() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO session_activity_counts VALUES (NEW.id, 1)
            ON CONFLICT (session_id) DO UPDATE SET updates = session_activity_counts.updates + 1;
            RETURN NEW;
        END;
        $$;
        CREATE TRIGGER count_session_activity AFTER UPDATE OF last_seen_at ON sessions
        FOR EACH ROW EXECUTE FUNCTION count_session_activity();",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    let org = org(&app, "key-session-activity").await;
    for write in Write::BOTH {
        let (id, _) = created(
            &app,
            &org.owner_token,
            json!({
                "name": format!("Existing key {write:?}"), "grant": { "role": "admin" }
            }),
        )
        .await;
        let now = app.clock.now();
        let token = testing::insert_session(&app.pool, org.id, org.owner, now).await;
        let caller = sessions::resolve(&app.pool, &token, now)
            .await
            .unwrap()
            .unwrap()
            .0;
        let touches = || async {
            sqlx::query_scalar::<_, i32>(
                "SELECT updates FROM session_activity_counts WHERE session_id = $1",
            )
            .bind(caller.session_id().as_uuid())
            .fetch_optional(&app.pool)
            .await
            .unwrap()
            .unwrap_or(0)
        };
        let mut blocker = testing::tenant_tx(&app.pool, org.id).await;
        match write {
            Write::Issue => {
                repo::sessions::lock_times(&mut blocker, caller.session_id())
                    .await
                    .unwrap()
                    .unwrap();
            }
            Write::Revoke => {
                repo::api_keys::lock(&mut blocker, ApiKeyId::from_uuid(id.parse().unwrap()))
                    .await
                    .unwrap()
                    .unwrap();
            }
        }
        app.clock.advance(Duration::from_secs(120));
        let pid = testing::backend_pid(&mut blocker).await;
        let release = async {
            testing::until_someone_waits_on(&app.pool, pid).await;
            assert_eq!(touches().await, 0);
            blocker.commit().await.unwrap();
        };
        let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(write.send(&app, token.cookie_value(), &id), release)
        })
        .await
        .expect("the key write reached the held row");
        assert_eq!(
            response.status,
            if matches!(write, Write::Issue) {
                201
            } else {
                204
            }
        );
        assert_eq!(touches().await, 1);
        let mut tx = testing::tenant_tx(&app.pool, org.id).await;
        let times = repo::sessions::lock_times(&mut tx, caller.session_id())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(times.last_seen_at, app.clock.now());
        tx.commit().await.unwrap();
    }
}

/// Spec §7.1 step 4: a refusal that comes after the session was accepted is its activity.
#[tokio::test]
async fn every_refusal_of_an_accepted_session_records_its_activity_once() {
    use std::time::Duration;

    let app = AuthApp::new().await;
    let org = org(&app, "key-refusals").await;
    let member = testing::insert_user(
        &app.pool,
        org.id,
        "member@key-refusals.example",
        OrgRole::Member,
        None,
    )
    .await;
    let member = session_for(&app.pool, org.id, member).await;
    let owner = &org.owner_token;
    let (id, _) = created(
        &app,
        owner,
        json!({ "name": "Existing key", "grant": { "role": "admin" } }),
    )
    .await;
    let existing = format!("/v1/api-keys/{id}");
    let unknown = format!("/v1/api-keys/{}", uuid::Uuid::new_v4());
    let valid = json!({ "name": "New key", "grant": { "role": "admin" } });
    let unknown_unit = json!({
        "name": "New key",
        "grant": { "role": "recruiter", "business_unit_id": uuid::Uuid::new_v4() }
    });
    let blank_name = json!({ "name": " ", "grant": { "role": "admin" } });
    let relay_without_unit = json!({
        "name": "New key", "grant": { "role": "admin" }, "inbound_email_relay": true
    });
    let taken = json!({ "name": "Existing key", "grant": { "role": "admin" } });
    let path = "/v1/api-keys";

    for (method, uri, token, body, status) in [
        ("POST", path, &member, Some(valid), 403),
        ("POST", path, owner, Some(unknown_unit), 404),
        ("POST", path, owner, Some(blank_name), 422),
        ("POST", path, owner, Some(relay_without_unit), 422),
        ("POST", path, owner, Some(taken), 409),
        ("GET", path, &member, None, 403),
        ("DELETE", existing.as_str(), &member, None, 403),
        ("DELETE", unknown.as_str(), owner, None, 404),
        ("DELETE", "/v1/api-keys/not-an-id", owner, None, 404),
    ] {
        // Far enough apart for each extension to be due.
        app.clock.advance(Duration::from_secs(600));
        let before = testing::snapshot(&app.pool, "sessions").await;
        let response = call(&app.router, method, uri, token, body).await;
        assert_eq!(response.status, status, "{method} {uri}: {}", response.text);
        let after = testing::snapshot(&app.pool, "sessions").await;
        let changed = before.iter().filter(|row| !after.contains(row)).count();
        assert_eq!(changed, 1, "{method} {uri} {status}");
    }
}

#[tokio::test]
async fn expiry_must_be_representable_after_the_stored_creation_time() {
    use std::time::Duration;

    let app = AuthApp::new().await;
    let org = org(&app, "key-expiry-precision").await;
    app.clock.advance(Duration::from_nanos(100));
    let response = create(
        &app,
        &org.owner_token,
        json!({
            "name": "Granularity test", "grant": { "role": "admin" },
            "expires_at": "2026-11-30T10:00:00.000000900Z",
        }),
    )
    .await;
    assert_eq!(response.status, 422);
    assert_eq!(response.json()["errors"][0]["code"], "expires_at.in_past");
    assert!(testing::snapshot(&app.pool, "api_keys").await.is_empty());
}

/// Coordinates the reset's hashing step so it can start while revocation is blocked and take
/// its write snapshot after sign-in, even on a database with repeatable-read defaults.
#[derive(Debug)]
struct HeldResetHash {
    gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
}

impl ats_core::auth::password::PasswordHasher for HeldResetHash {
    fn hash(&self, password: &str) -> Result<String, ats_core::auth::password::HashingFailed> {
        let (started, release) = self
            .gate
            .lock()
            .unwrap()
            .take()
            .expect("one password reset");
        started.send(()).expect("observe recovery at its hash step");
        release.recv().expect("release recovery after sign-in");
        ats_core::auth::password::Argon2Passwords::new().hash(password)
    }

    fn verify(
        &self,
        password: &str,
        stored: Option<&str>,
    ) -> ats_core::auth::password::Verification {
        ats_core::auth::password::Argon2Passwords::new().verify(password, stored)
    }
}

#[tokio::test]
async fn a_timed_out_write_releases_the_account_for_sign_in_and_recovery() {
    use ats_api::app::{AuthConfig, LayerConfig};
    use ats_core::{auth::sessions, repo};
    use common::team::{OWNER_EMAIL, OWNER_PASSWORD};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;
    use tokio::sync::oneshot;

    let app = AuthApp::with_repeatable_read(None).await;
    for (write, slug) in [
        (Write::Issue, "key-issue-timeout"),
        (Write::Revoke, "key-revoke-timeout"),
    ] {
        let org = common::team::org(&app, slug).await;
        let (id, _) = created(
            &app,
            &org.owner_token,
            json!({
                "name": "Existing key", "grant": { "role": "admin" }
            }),
        )
        .await;
        let start = common::start_time();
        let reset = testing::insert_password_reset(&app.pool, org.id, org.owner, start).await;
        let token = testing::insert_session(&app.pool, org.id, org.owner, start).await;
        let caller = sessions::resolve(&app.pool, &token, start)
            .await
            .unwrap()
            .unwrap()
            .0;
        let mut tx = testing::tenant_tx(&app.pool, org.id).await;
        repo::sessions::lock_times(&mut tx, caller.session_id())
            .await
            .unwrap()
            .unwrap();
        let pid = testing::backend_pid(&mut tx).await;
        let (started, mut recovery_started) = oneshot::channel();
        let (release_recovery, release) = mpsc::channel();
        let reset_router = ats_api::app::router(
            common::state(app.pool.clone())
                .with_clock(app.clock.clone())
                .with_auth(AuthConfig {
                    public_origin: Some(common::ORIGIN.to_owned()),
                    ..AuthConfig::default()
                })
                .with_passwords(Arc::new(HeldResetHash {
                    gate: Mutex::new(Some((started, release))),
                })),
            LayerConfig::default(),
        );
        let (sign_in, recovered) = tokio::time::timeout(Duration::from_secs(6), async {
            let complete_write = async {
                let response = write.send(&app, token.cookie_value(), &id).await;
                assert_eq!(response.status, 503);
                assert_eq!(response.headers["retry-after"], "2");
                recovery_started.try_recv().expect("recovery started during the lock wait");
                tx.commit().await.unwrap();
            };
            let start_sign_in = async {
                testing::until_someone_waits_on(&app.pool, pid).await;
                let response = common::sign_in(&app.router, slug, OWNER_EMAIL, OWNER_PASSWORD).await;
                release_recovery.send(()).expect("release the reset hash");
                response
            };
            let confirm_reset = async {
                testing::until_someone_waits_on(&app.pool, pid).await;
                let body = json!({ "token": reset.expose(), "new_password": "new long password for test" });
                common::send(
                    &reset_router,
                    common::session_request("POST", "/v1/auth/password-reset/confirm", None, Some(&body)),
                ).await
            };
            let ((), sign_in, recovery) = tokio::join!(complete_write, start_sign_in, confirm_reset);
            (sign_in, recovery)
        }).await.expect("sign-in and recovery finish after the lock releases");
        assert_eq!(sign_in.status, 200);
        assert_eq!(recovered.status, 204);
        let new_session = session_for(&app.pool, org.id, org.owner).await;
        let listed = call(&app.router, "GET", "/v1/api-keys", &new_session, None)
            .await
            .json();
        assert_eq!(listed["api_keys"].as_array().unwrap().len(), 1);
        assert_eq!(listed["api_keys"][0]["revoked_at"], Value::Null);
    }
}

/// Spec §7.7: these routes record no use for an API key, whatever the answer.
#[tokio::test]
async fn an_api_key_that_calls_the_key_routes_records_no_use() {
    let app = AuthApp::new().await;
    let org = org(&app, "key-as-caller").await;
    let (id, key) = created(
        &app,
        &org.owner_token,
        json!({ "name": "Caller", "grant": { "role": "admin" } }),
    )
    .await;
    for (method, uri, body, status) in [
        ("POST", "/v1/api-keys".to_owned(), "{}", 422),
        ("POST", "/v1/api-keys".to_owned(), "{", 400),
        (
            "POST",
            "/v1/api-keys".to_owned(),
            r#"{"name":"New","grant":{"role":"admin"}}"#,
            403,
        ),
        ("GET", "/v1/api-keys".to_owned(), "", 403),
        ("DELETE", format!("/v1/api-keys/{id}"), "", 403),
    ] {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(&uri)
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap();
        let response = common::send(&app.router, common::from_peer(request, common::PEER)).await;
        assert_eq!(response.status, status, "{method} {uri}: {}", response.text);
    }
    let listed = call(&app.router, "GET", "/v1/api-keys", &org.owner_token, None).await;
    assert_eq!(listed.json()["api_keys"][0]["last_used_at"], Value::Null);
}
