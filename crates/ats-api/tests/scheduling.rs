//! Scheduling preferences and interviewer pools over HTTP (interview scheduling spec §§5.1,
//! 5.3, 7.1, 7.3).

mod common;

use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::auth::{OrgRole, UserStatus};
use ats_core::ids::UserId;
use ats_core::scheduling::lock::lock_interviewers;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, call};

const PREFERENCES: &str = "/v1/me/scheduling-preferences";

/// The text of the one value `sql` reads, in system scope.
async fn scalar(app: &AuthApp, sql: &str) -> String {
    testing::system_scalar(&app.pool, sql)
        .await
        .expect("a value")
}

const STORED: &str = "SELECT count(*)::text FROM scheduling_preferences";

async fn execute(app: &AuthApp, sql: String) {
    testing::system_execute(&app.pool, &sql).await;
}

async fn with_key(app: &AuthApp, method: &str, uri: &str, key: &str, body: Option<Value>) -> u16 {
    let mut request = common::session_request(method, uri, None, body.as_ref());
    let value = format!("Bearer {key}").parse().expect("a header value");
    request.headers_mut().insert("authorization", value);
    let response = common::send(&app.router, request).await;
    response.status.as_u16()
}

fn week() -> Value {
    json!({ "mon": [{ "start": "09:00", "end": "12:00" }, { "start": "13:00", "end": "24:00" }] })
}

fn preferences() -> Value {
    json!({ "time_zone": "America/Sao_Paulo", "weekly_hours": week() })
}

#[tokio::test]
async fn preferences_start_as_defaults_and_each_save_raises_the_revision() {
    let app = AuthApp::new().await;
    let (org, _) = testing::create_organization(&app.pool, "preferences").await;
    let role = OrgRole::Member;
    let user = testing::insert_user(&app.pool, org, "ivy@acme.example", role, None).await;
    let token = common::session_for(&app.pool, org, user).await;

    let unset = call(&app.router, "GET", PREFERENCES, &token, None).await;
    assert_eq!(unset.status, 200, "{}", unset.text);
    assert_eq!(
        unset.json(),
        json!({
            "time_zone": null, "weekly_hours": null, "buffer_minutes": 15, "daily_cap": 3,
            "updated_at": null,
        })
    );

    for cap in [5, 6] {
        let mut body = preferences();
        body["daily_cap"] = json!(cap);
        let saved = call(&app.router, "PUT", PREFERENCES, &token, Some(body)).await;
        assert_eq!(saved.status, 200, "{}", saved.text);
    }
    let read = call(&app.router, "GET", PREFERENCES, &token, None).await;
    assert_eq!(read.json()["time_zone"], "America/Sao_Paulo");
    assert_eq!(read.json()["daily_cap"], 6);
    assert_eq!(read.json()["weekly_hours"]["mon"], week()["mon"]);
    assert_eq!(read.json()["weekly_hours"]["tue"], json!([]));

    let revision = "SELECT revision::text FROM scheduling_preferences";
    assert_eq!(scalar(&app, revision).await, "2");
    let audited = "SELECT count(*)::text FROM audit_logs
        WHERE action = 'scheduling.preferences_updated' AND details = '{}'";
    assert_eq!(scalar(&app, audited).await, "2");
}

#[tokio::test]
async fn each_rule_refuses_with_its_code_and_stores_nothing() {
    let app = AuthApp::new().await;
    let (org, _) = testing::create_organization(&app.pool, "rules").await;
    let user =
        testing::insert_user(&app.pool, org, "ivy@acme.example", OrgRole::Member, None).await;
    let token = common::session_for(&app.pool, org, user).await;
    let monday = |intervals: Value| ("weekly_hours", json!({ "mon": intervals }));
    let interval = |start: &str, end: &str| json!({ "start": start, "end": end });

    for ((member, value), code) in [
        (
            ("time_zone", json!("+03:00")),
            "scheduling.time_zone_unknown",
        ),
        (
            ("time_zone", json!("Mars/Olympus")),
            "scheduling.time_zone_unknown",
        ),
        (
            monday(json!([interval("09:10", "10:00")])),
            "scheduling.hours_invalid",
        ),
        (
            monday(json!([
                interval("09:00", "11:00"),
                interval("10:00", "12:00")
            ])),
            "scheduling.hours_invalid",
        ),
        (
            monday(json!([
                interval("13:00", "14:00"),
                interval("09:00", "10:00")
            ])),
            "scheduling.hours_invalid",
        ),
        (
            monday(json!([interval("10:00", "10:00")])),
            "scheduling.hours_invalid",
        ),
        (
            monday(json!([interval("09:00", "24:15")])),
            "scheduling.hours_invalid",
        ),
        (("weekly_hours", json!({})), "scheduling.hours_invalid"),
        (("buffer_minutes", json!(7)), "scheduling.buffer_invalid"),
        (("buffer_minutes", json!(125)), "scheduling.buffer_invalid"),
        (("daily_cap", json!(0)), "scheduling.daily_cap_invalid"),
        (("daily_cap", json!(21)), "scheduling.daily_cap_invalid"),
    ] {
        let mut body = preferences();
        body[member] = value.clone();
        let refused = call(&app.router, "PUT", PREFERENCES, &token, Some(body)).await;
        assert_eq!(refused.status, 422, "{member} {value}: {}", refused.text);
        assert_eq!(
            refused.json()["errors"][0]["code"],
            code,
            "{member} {value}"
        );
    }

    let mut unknown = preferences();
    unknown["weekly_hours"]["funday"] = json!([]);
    let refused = call(&app.router, "PUT", PREFERENCES, &token, Some(unknown)).await;
    assert_eq!(refused.status, 422, "{}", refused.text);
    assert_eq!(scalar(&app, STORED).await, "0");
}

#[tokio::test]
async fn a_preference_write_waits_while_the_interviewer_lock_is_held() {
    let app = AuthApp::new().await;
    let (org, _) = testing::create_organization(&app.pool, "lock").await;
    let user =
        testing::insert_user(&app.pool, org, "ivy@acme.example", OrgRole::Member, None).await;
    let token = common::session_for(&app.pool, org, user).await;

    let mut holder =
        testing::guarded_tenant_tx(&app.pool, org, std::time::Duration::from_secs(5)).await;
    let pid = testing::backend_pid(&mut holder).await;
    lock_interviewers(&mut holder, &[user]).await.unwrap();

    let mut write = std::pin::pin!(call(
        &app.router,
        "PUT",
        PREFERENCES,
        &token,
        Some(preferences()),
    ));
    tokio::select! {
        response = &mut write => panic!("the write did not wait: {}", response.text),
        () = testing::until_someone_waits_on(&app.pool, pid) => {}
    }
    assert_eq!(scalar(&app, STORED).await, "0");
    holder.commit().await.unwrap();
    let saved = write.await;
    assert_eq!(saved.status, 200, "{}", saved.text);
}

struct Pools {
    app: AuthApp,
    org: ats_core::ids::OrganizationId,
    pools: String,
    recruiter: String,
    interviewer: UserId,
    second: UserId,
}

impl Pools {
    async fn new(slug: &str) -> Self {
        let app = AuthApp::new().await;
        let (org, _) = testing::create_organization(&app.pool, slug).await;
        let unit = testing::create_business_unit(&app.pool, org, "Sales").await;
        let member = async |email: &str, role: BusinessUnitRole| {
            let user = testing::insert_user(&app.pool, org, email, OrgRole::Member, None).await;
            testing::insert_membership(&app.pool, org, user, unit, role).await;
            user
        };
        let rita = member("rita@acme.example", BusinessUnitRole::Recruiter).await;
        let interviewer = member("ivan@acme.example", BusinessUnitRole::Interviewer).await;
        let second = member("sam@acme.example", BusinessUnitRole::HiringManager).await;
        let recruiter = common::session_for(&app.pool, org, rita).await;
        Self {
            pools: format!("/v1/business-units/{}/interviewer-pools", unit.as_uuid()),
            app,
            org,
            recruiter,
            interviewer,
            second,
        }
    }

    async fn send(&self, method: &str, uri: &str, body: Option<Value>) -> common::TestResponse {
        call(&self.app.router, method, uri, &self.recruiter, body).await
    }

    async fn create(&self, name: &str, members: &[UserId]) -> common::TestResponse {
        let body = json!({
            "name": name, "allocation": "round_robin", "member_user_ids": members,
        });
        self.send("POST", &self.pools, Some(body)).await
    }
}

fn eligibility(pool: &Value) -> Vec<&str> {
    pool["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["eligibility"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_pool_shows_why_each_member_cannot_be_booked() {
    let fixture = Pools::new("eligibility").await;
    let created = fixture
        .create(" Panel ", &[fixture.interviewer, fixture.second])
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let pool = created.json();
    assert_eq!(pool["name"], "Panel");
    assert_eq!(pool["members"][1]["position"], 1);
    assert_eq!(eligibility(&pool), ["not_connected", "not_connected"]);
    let one = format!("{}/{}", fixture.pools, pool["id"].as_str().unwrap());

    let org = fixture.org.as_uuid();
    for user in [fixture.interviewer, fixture.second] {
        let connect = format!(
            "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
                 provider_account_id, refresh_token, granted_scopes, status, revision,
                 token_version, created_at, updated_at)
             VALUES (gen_random_uuid(), '{org}', '{user}', 'google', '{user}', '\\x00', '{{}}',
                 'active', 1, 1, now(), now())"
        );
        execute(&fixture.app, connect).await;
    }
    let connected = fixture.send("GET", &one, None).await.json();
    assert_eq!(
        eligibility(&connected),
        ["no_preferences", "no_preferences"]
    );

    let saved = format!(
        "INSERT INTO scheduling_preferences (organization_id, user_id, time_zone, weekly_hours,
             revision, updated_at)
         VALUES ('{org}', '{}', 'Etc/UTC', '{{}}', 1, now())",
        fixture.interviewer
    );
    execute(&fixture.app, saved).await;
    let revoked = format!(
        "UPDATE calendar_connections
         SET status = 'needs_reconnect', status_reason = 'token_revoked'
         WHERE user_id = '{}'",
        fixture.second
    );
    execute(&fixture.app, revoked).await;
    let ready = fixture.send("GET", &one, None).await.json();
    assert_eq!(eligibility(&ready), ["eligible", "needs_reconnect"]);

    testing::set_user_status(
        &fixture.app.pool,
        fixture.interviewer,
        UserStatus::Deactivated,
    )
    .await;
    let gone = fixture.send("GET", &fixture.pools, None).await.json();
    assert_eq!(
        eligibility(&gone["items"][0]),
        ["no_access", "needs_reconnect"]
    );
}

#[tokio::test]
async fn member_and_name_rules_refuse_and_the_cursor_follows_its_member() {
    let fixture = Pools::new("rules-pool").await;
    let (other, _) = testing::create_organization(&fixture.app.pool, "rules-other").await;
    let stranger = testing::insert_user(
        &fixture.app.pool,
        other,
        "owner@other.example",
        OrgRole::Owner,
        None,
    )
    .await;
    let twenty_one: Vec<UserId> = (0..21).map(|_| UserId::new()).collect();
    for (name, members, code) in [
        ("A", vec![stranger], "pool.member_without_access"),
        ("A", vec![], "pool.member_count"),
        ("A", twenty_one, "pool.member_count"),
        (
            "A",
            vec![fixture.second, fixture.second],
            "pool.member_duplicate",
        ),
        ("  ", vec![fixture.second], "pool.name_invalid"),
    ] {
        let refused = fixture.create(name, &members).await;
        assert_eq!(refused.status, 422, "{code}: {}", refused.text);
        assert_eq!(refused.json()["errors"][0]["code"], code);
        assert!(!refused.text.contains(&stranger.to_string()));
    }
    let first = fixture
        .create("Secret panel name", &[fixture.interviewer, fixture.second])
        .await
        .json();
    let taken = fixture.create("Secret panel name", &[fixture.second]).await;
    assert_eq!(taken.json()["errors"][0]["code"], "pool.name_taken");

    let id = first["id"].as_str().unwrap();
    let one = format!("{}/{id}", fixture.pools);
    let cursor = "SELECT COALESCE(round_robin_cursor::text, 'none') FROM interviewer_pools";
    let set = format!(
        "UPDATE interviewer_pools SET round_robin_cursor = '{}'",
        fixture.second
    );
    execute(&fixture.app, set).await;
    let reordered = json!({ "member_user_ids": [fixture.second, fixture.interviewer] });
    let changed = fixture.send("PATCH", &one, Some(reordered)).await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    assert_eq!(
        scalar(&fixture.app, cursor).await,
        fixture.second.to_string()
    );
    let without = json!({ "member_user_ids": [fixture.interviewer] });
    fixture.send("PATCH", &one, Some(without)).await;
    assert_eq!(scalar(&fixture.app, cursor).await, "none");

    let archive = format!("{one}/archive");
    for _ in 0..2 {
        let archived = fixture.send("POST", &archive, None).await;
        assert_eq!(archived.status, 200, "{}", archived.text);
        assert!(archived.json()["archived_at"].is_string());
    }
    let listed = fixture.send("GET", &fixture.pools, None).await.json();
    assert_eq!(listed["items"], json!([]));
    let all = format!("{}?include_archived=true", fixture.pools);
    let listed = fixture.send("GET", &all, None).await.json();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    let again = fixture.create("Secret panel name", &[fixture.second]).await;
    assert_eq!(again.status, 201, "an archived pool frees its name");

    let audit = scalar(
        &fixture.app,
        "SELECT string_agg(action || ' ' || details::text, E'\\n' ORDER BY occurred_at, id)
         FROM audit_logs WHERE action LIKE 'scheduling.%'",
    )
    .await;
    assert!(!audit.contains("Secret"), "{audit}");
    for (action, count) in [
        ("scheduling.pool_created", 2),
        ("scheduling.pool_updated", 2),
        ("scheduling.pool_archived", 1),
    ] {
        assert_eq!(audit.matches(action).count(), count, "{action}: {audit}");
    }
}

#[tokio::test]
async fn a_member_needs_access_in_the_unit_of_the_pool() {
    let fixture = Pools::new("unit-access").await;
    let (pool, org) = (&fixture.app.pool, fixture.org);
    let insert =
        async |email: &str| testing::insert_user(pool, org, email, OrgRole::Member, None).await;
    let outsider = insert("nora@acme.example").await;
    let elsewhere = insert("eli@acme.example").await;
    let other_unit = testing::create_business_unit(pool, org, "Support").await;
    let role = BusinessUnitRole::Interviewer;
    testing::insert_membership(pool, org, elsewhere, other_unit, role).await;

    for user in [outsider, elsewhere] {
        let refused = fixture.create("Panel", &[fixture.second, user]).await;
        assert_eq!(refused.status, 422, "{}", refused.text);
        assert_eq!(
            refused.json()["errors"][0]["code"],
            "pool.member_without_access"
        );
    }

    let created = fixture.create("Panel", &[fixture.interviewer]).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let removed = format!(
        "DELETE FROM business_unit_memberships WHERE user_id = '{}'",
        fixture.interviewer
    );
    execute(&fixture.app, removed).await;
    let listed = fixture.send("GET", &fixture.pools, None).await.json();
    assert_eq!(eligibility(&listed["items"][0]), ["no_access"]);
}

#[tokio::test]
async fn an_interviewer_gets_no_pool_operation_and_a_key_no_preferences() {
    let fixture = Pools::new("access").await;
    let pool = fixture.create("Panel", &[fixture.second]).await.json();
    let one = format!("{}/{}", fixture.pools, pool["id"].as_str().unwrap());
    let interviewer =
        common::session_for(&fixture.app.pool, fixture.org, fixture.interviewer).await;
    let body = json!({
        "name": "Other", "allocation": "least_busy", "member_user_ids": [fixture.second],
    });
    for (method, uri, body) in [
        ("GET", fixture.pools.clone(), None),
        ("POST", fixture.pools.clone(), Some(body)),
        ("GET", one.clone(), None),
        ("PATCH", one.clone(), Some(json!({ "name": "Other" }))),
        ("POST", format!("{one}/archive"), None),
    ] {
        let router = &fixture.app.router;
        let refused = call(router, method, &uri, &interviewer, body).await;
        assert_eq!(refused.status, 403, "{method} {uri}: {}", refused.text);
    }

    let owner = testing::insert_user(
        &fixture.app.pool,
        fixture.org,
        "owner@acme.example",
        OrgRole::Owner,
        None,
    )
    .await;
    let owner = common::session_for(&fixture.app.pool, fixture.org, owner).await;
    let key = call(
        &fixture.app.router,
        "POST",
        "/v1/api-keys",
        &owner,
        Some(json!({ "name": "sync", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let key = key.json()["key"].as_str().unwrap().to_owned();
    for (method, body) in [("GET", None), ("PUT", Some(preferences()))] {
        let status = with_key(&fixture.app, method, PREFERENCES, &key, body).await;
        assert_eq!(status, 403, "{method}");
    }
    let listed = with_key(&fixture.app, "GET", &fixture.pools, &key, None).await;
    assert_eq!(listed, 200);
}
