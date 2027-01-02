//! ATS-001 S4 AC 4: the organization and business unit endpoints of spec §7.6, with the
//! Country Pack defaults, tax ID validation and its codes, the last-active-unit `409`, and the
//! `is_external_client` `409`. Also `GET /v1/roles` (AC 2) and `Me` with memberships.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    first_unit: BusinessUnitId,
    owner: String,
}

impl Org {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        common::assert_rls_applies(&app.pool).await;
        let (id, first_unit) = testing::create_organization(&app.pool, "acme").await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            first_unit,
            owner,
        }
    }

    async fn user(&self, email: &str, role: OrgRole) -> (UserId, String) {
        let user = testing::insert_user(&self.app.pool, self.id, email, role, None).await;
        (
            user,
            common::session_for(&self.app.pool, self.id, user).await,
        )
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> TestResponse {
        call(&self.app.router, method, uri, token, body).await
    }

    async fn create(&self, body: Value) -> TestResponse {
        self.call(&self.owner, "POST", "/v1/business-units", Some(body))
            .await
    }
}

fn assert_validation(response: &TestResponse, pointer: &str, code: &str) {
    assert_eq!(response.status, 422, "{}", response.text);
    let body = response.json();
    assert_eq!(body["type"], "urn:talvoro:problem:validation-failed");
    let errors = body["errors"].as_array().unwrap();
    assert!(
        errors
            .iter()
            .any(|e| e["pointer"] == pointer && e["code"] == code),
        "{pointer} {code}: {body}"
    );
}

fn assert_conflict(response: &TestResponse) {
    assert_eq!(response.status, 409, "{}", response.text);
    assert_eq!(response.json()["type"], "urn:talvoro:problem:conflict");
}

#[tokio::test]
async fn creating_a_unit_takes_the_pack_defaults_and_validates_the_tax_id() {
    let org = Org::new().await;
    let br = org
        .create(json!({ "name": "  Acme Brasil ", "country_code": "BR", "tax_id": "11.222.333/0001-81" }))
        .await;
    assert_eq!(br.status, 201, "{}", br.text);
    let br = br.json();
    assert_eq!(br["name"], "Acme Brasil");
    assert_eq!(br["currency_code"], "BRL");
    assert_eq!(br["distance_unit"], "km");
    assert_eq!(br["tax_id"], "11222333000181");
    assert_eq!(br["is_external_client"], false);
    assert_eq!(br["branding_config"], json!({}));
    assert_eq!(br["archived"], false);

    let us = org
        .create(json!({ "name": "Acme US", "country_code": "US", "tax_id": "12-3456789" }))
        .await;
    assert_eq!(us.status, 201, "{}", us.text);
    assert_eq!(
        (
            us.json()["currency_code"].clone(),
            us.json()["distance_unit"].clone()
        ),
        (json!("USD"), json!("mi"))
    );

    let chosen = org
        .create(json!({
            "name": "Acme Deutschland", "country_code": "DE", "tax_id": "DE 113 866 163",
            "currency_code": "USD", "distance_unit": "mi", "is_external_client": true,
            "branding_config": { "display_name": "Acme DE", "accent_color": "#1A2B3C" }
        }))
        .await;
    assert_eq!(chosen.status, 201, "{}", chosen.text);
    let chosen = chosen.json();
    assert_eq!(chosen["tax_id"], "DE113866163");
    assert_eq!(chosen["currency_code"], "USD");
    assert_eq!(chosen["distance_unit"], "mi");
    assert_eq!(chosen["is_external_client"], true);
    assert_eq!(chosen["branding_config"]["accent_color"], "#1A2B3C");

    for (country, tax_id, code) in [
        ("BR", "11.222.333/0001-82", "tax_id.invalid_checksum"),
        ("BR", "1122", "tax_id.invalid_format"),
        ("US", "00-1234567", "tax_id.invalid_value"),
        ("DE", "DE113866164", "tax_id.invalid_checksum"),
    ] {
        let response = org
            .create(json!({ "name": format!("Bad {country} {code}"), "country_code": country, "tax_id": tax_id }))
            .await;
        assert_validation(&response, "/tax_id", code);
        assert!(!response.text.contains(tax_id), "the value is never echoed");
    }
    assert_validation(
        &org.create(json!({ "name": "x", "country_code": "ZZ" }))
            .await,
        "/country_code",
        "country_code.unknown",
    );
    assert_validation(
        &org.create(json!({ "name": "x", "country_code": "BR", "currency_code": "BRX" }))
            .await,
        "/currency_code",
        "currency_code.unknown",
    );
    assert_validation(
        &org.create(json!({ "name": " ", "country_code": "BR" }))
            .await,
        "/name",
        "name.invalid_length",
    );
    assert_validation(
        &org.create(json!({ "name": "y", "country_code": "BR", "branding_config": { "accent_color": "red" } })).await,
        "/branding_config/accent_color",
        "branding_config.accent_color.invalid_format",
    );
    let unknown = org
        .create(json!({ "name": "y", "country_code": "BR", "branding_config": { "logo": "x" } }))
        .await;
    assert_eq!(unknown.status, 422, "{}", unknown.text);

    // Names are unique among active units, case-insensitively.
    assert_conflict(
        &org.create(json!({ "name": "acme brasil", "country_code": "BR" }))
            .await,
    );
}

#[tokio::test]
async fn changing_the_country_revalidates_the_tax_id_and_keeps_currency_and_distance() {
    let org = Org::new().await;
    let created = org
        .create(
            json!({ "name": "Acme Brasil", "country_code": "BR", "tax_id": "11.222.333/0001-81" }),
        )
        .await
        .json();
    let uri = format!("/v1/business-units/{}", created["id"].as_str().unwrap());

    let to_us = org
        .call(
            &org.owner,
            "PATCH",
            &uri,
            Some(json!({ "country_code": "US" })),
        )
        .await;
    assert_validation(&to_us, "/tax_id", "tax_id.invalid_format");

    let moved = org
        .call(
            &org.owner,
            "PATCH",
            &uri,
            Some(json!({ "country_code": "US", "tax_id": "12-3456789" })),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    let moved = moved.json();
    assert_eq!(moved["country_code"], "US");
    assert_eq!(moved["tax_id"], "123456789");
    assert_eq!(
        moved["currency_code"], "BRL",
        "a country change keeps the currency"
    );
    assert_eq!(moved["distance_unit"], "km", "and the distance unit");

    let cleared = org
        .call(
            &org.owner,
            "PATCH",
            &uri,
            Some(json!({ "tax_id": null, "name": "Acme US" })),
        )
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.text);
    assert_eq!(cleared.json()["tax_id"], Value::Null);
    assert_eq!(cleared.json()["name"], "Acme US");

    let kept = org
        .call(
            &org.owner,
            "PATCH",
            &uri,
            Some(json!({ "distance_unit": "mi" })),
        )
        .await
        .json();
    assert_eq!(kept["name"], "Acme US");
    assert_eq!(kept["distance_unit"], "mi");

    let first = org.first_unit;
    let taken = org
        .call(
            &org.owner,
            "PATCH",
            &format!("/v1/business-units/{first}"),
            Some(json!({ "name": "ACME us" })),
        )
        .await;
    assert_conflict(&taken);
}

#[tokio::test]
async fn a_unit_with_client_reviewers_cannot_stop_being_an_external_client() {
    let org = Org::new().await;
    let unit = org.first_unit;
    let uri = format!("/v1/business-units/{unit}");
    let external = org
        .call(
            &org.owner,
            "PATCH",
            &uri,
            Some(json!({ "is_external_client": true })),
        )
        .await;
    assert_eq!(external.status, 200, "{}", external.text);
    let (reviewer, _) = org.user("reviewer@example.com", OrgRole::Member).await;
    testing::insert_membership(
        &org.app.pool,
        org.id,
        reviewer,
        unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;

    let before = testing::tenant_digest(&org.app.pool).await;
    assert_conflict(
        &org.call(
            &org.owner,
            "PATCH",
            &uri,
            Some(json!({ "is_external_client": false })),
        )
        .await,
    );
    assert_eq!(
        testing::tenant_digest(&org.app.pool).await,
        before,
        "nothing changed"
    );
    // Other changes to the unit still work.
    let renamed = org
        .call(
            &org.owner,
            "PATCH",
            &uri,
            Some(json!({ "name": "Client Co" })),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(renamed.json()["is_external_client"], true);
}

#[tokio::test]
async fn the_last_active_unit_cannot_be_archived() {
    let org = Org::new().await;
    let first = format!("/v1/business-units/{}", org.first_unit);
    assert_conflict(
        &org.call(&org.owner, "POST", &format!("{first}/archive"), None)
            .await,
    );

    let second = org
        .create(json!({ "name": "Second", "country_code": "GB" }))
        .await
        .json();
    let second = format!("/v1/business-units/{}", second["id"].as_str().unwrap());
    let archived = org
        .call(&org.owner, "POST", &format!("{first}/archive"), None)
        .await;
    assert_eq!(archived.status, 200, "{}", archived.text);
    assert_eq!(archived.json()["archived"], true);
    assert!(archived.json()["archived_at"].is_string());
    // Idempotent.
    assert_eq!(
        org.call(&org.owner, "POST", &format!("{first}/archive"), None)
            .await
            .status,
        200
    );
    // Now the second is the last active one.
    assert_conflict(
        &org.call(&org.owner, "POST", &format!("{second}/archive"), None)
            .await,
    );

    // The archived unit is listed only with include_archived, which needs the permission.
    let listed = org
        .call(&org.owner, "GET", "/v1/business-units", None)
        .await
        .json();
    assert_eq!(listed["business_units"].as_array().unwrap().len(), 1);
    let all = org
        .call(
            &org.owner,
            "GET",
            "/v1/business-units?include_archived=true",
            None,
        )
        .await
        .json();
    assert_eq!(all["business_units"].as_array().unwrap().len(), 2);

    // A new unit may take an archived unit's name; unarchiving then conflicts.
    let reuse = org
        .create(json!({ "name": "acme unit", "country_code": "BR" }))
        .await;
    assert_eq!(reuse.status, 201, "{}", reuse.text);
    assert_conflict(
        &org.call(&org.owner, "POST", &format!("{first}/unarchive"), None)
            .await,
    );
    let renamed = org
        .call(
            &org.owner,
            "PATCH",
            &format!(
                "/v1/business-units/{}",
                reuse.json()["id"].as_str().unwrap()
            ),
            Some(json!({ "name": "Other" })),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    let unarchived = org
        .call(&org.owner, "POST", &format!("{first}/unarchive"), None)
        .await;
    assert_eq!(unarchived.status, 200, "{}", unarchived.text);
    assert_eq!(unarchived.json()["archived"], false);
    assert_eq!(unarchived.json()["archived_at"], Value::Null);
}

#[tokio::test]
async fn members_see_and_act_only_where_the_matrix_allows() {
    let org = Org::new().await;
    let own = org.first_unit;
    let other = testing::create_business_unit(&org.app.pool, org.id, "other").await;
    let archived = testing::create_business_unit(&org.app.pool, org.id, "old").await;
    testing::set_business_unit_state(&org.app.pool, archived, true, false).await;
    let (member, token) = org.user("member@example.com", OrgRole::Member).await;
    for unit in [own, archived] {
        testing::insert_membership(
            &org.app.pool,
            org.id,
            member,
            unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
    }

    let listed = org.call(&token, "GET", "/v1/business-units", None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    let ids: Vec<_> = listed.json()["business_units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, [own.to_string()]);
    assert_eq!(
        org.call(
            &token,
            "GET",
            "/v1/business-units?include_archived=true",
            None
        )
        .await
        .status,
        403
    );

    assert_eq!(
        org.call(&token, "GET", &format!("/v1/business-units/{own}"), None)
            .await
            .status,
        200
    );
    let forbidden = org
        .call(&token, "GET", &format!("/v1/business-units/{other}"), None)
        .await;
    assert_eq!(forbidden.status, 403, "{}", forbidden.text);
    assert_eq!(forbidden.json()["type"], "urn:talvoro:problem:forbidden");
    assert_eq!(
        org.call(
            &token,
            "GET",
            &format!("/v1/business-units/{archived}"),
            None
        )
        .await
        .status,
        404
    );
    assert_eq!(
        org.call(&token, "GET", "/v1/business-units/not-a-uuid", None)
            .await
            .status,
        404
    );
    assert_eq!(
        org.call(
            &org.owner,
            "GET",
            &format!("/v1/business-units/{archived}"),
            None
        )
        .await
        .status,
        200
    );

    // Changes need business_units.manage: 403 in the own organization, also for an own unit.
    let before = testing::tenant_digest(&org.app.pool).await;
    for (method, uri, body) in [
        (
            "POST",
            "/v1/business-units".to_owned(),
            Some(json!({ "name": "Mine", "country_code": "BR" })),
        ),
        (
            "PATCH",
            format!("/v1/business-units/{own}"),
            Some(json!({ "name": "Mine" })),
        ),
        ("POST", format!("/v1/business-units/{own}/archive"), None),
        (
            "POST",
            format!("/v1/business-units/{archived}/unarchive"),
            None,
        ),
        (
            "PATCH",
            "/v1/organization".to_owned(),
            Some(json!({ "name": "Mine" })),
        ),
    ] {
        let response = org.call(&token, method, &uri, body).await;
        assert_eq!(response.status, 403, "{method} {uri}: {}", response.text);
    }
    assert_eq!(testing::tenant_digest(&org.app.pool).await, before);
    // An unknown unit is 404 before the permission check.
    let unknown = BusinessUnitId::new();
    assert_eq!(
        org.call(
            &token,
            "PATCH",
            &format!("/v1/business-units/{unknown}"),
            Some(json!({}))
        )
        .await
        .status,
        404
    );

    // Me: the member's active units with the role and the permissions held there.
    let me = common::me(&org.app.router, &token).await.json();
    let units = me["business_units"].as_array().unwrap();
    assert_eq!(units.len(), 1, "{me}");
    assert_eq!(units[0]["id"], own.to_string());
    assert_eq!(units[0]["role"], "interviewer");
    assert_eq!(
        me["permissions"]["business_units"][own.to_string()],
        json!([
            "business_unit.read",
            "jobs.read",
            "interviews.feedback.write",
            "referrals.create"
        ])
    );
    assert_eq!(
        me["permissions"]["organization"],
        json!(["organization.read", "users.read", "roles.read"])
    );
    let owner_me = common::me(&org.app.router, &org.owner).await.json();
    assert_eq!(
        owner_me["business_units"].as_array().unwrap().len(),
        3,
        "{owner_me}"
    );
    assert!(
        owner_me["business_units"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["role"].is_null())
    );
}

#[tokio::test]
async fn the_organization_can_be_read_by_everyone_and_renamed_by_managers() {
    let org = Org::new().await;
    let (_, member) = org.user("member@example.com", OrgRole::Member).await;
    let (_, admin) = org.user("admin@example.com", OrgRole::Admin).await;
    let read = org.call(&member, "GET", "/v1/organization", None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    let read = read.json();
    assert_eq!(read["id"], org.id.to_string());
    assert_eq!(read["slug"], "acme");
    assert!(read["created_at"].is_string());

    assert!(read.get("outreach_daily_cap").is_none());
    let settings = org.call(&admin, "GET", "/v1/organization", None).await;
    assert_eq!(settings.status, 200, "{}", settings.text);
    assert_eq!(settings.json()["outreach_daily_cap"], 40);

    let renamed = org
        .call(
            &admin,
            "PATCH",
            "/v1/organization",
            Some(json!({ "name": "  Acme Global  " })),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(renamed.json()["name"], "Acme Global");
    assert_eq!(renamed.json()["outreach_daily_cap"], 40);
    assert_eq!(renamed.json()["slug"], "acme");
    assert_validation(
        &org.call(
            &admin,
            "PATCH",
            "/v1/organization",
            Some(json!({ "name": "" })),
        )
        .await,
        "/name",
        "name.invalid_length",
    );
    let slug = org
        .call(
            &admin,
            "PATCH",
            "/v1/organization",
            Some(json!({ "name": "x", "slug": "other" })),
        )
        .await;
    assert_eq!(slug.status, 422, "the slug cannot change: {}", slug.text);
    assert_eq!(
        org.call(&member, "GET", "/v1/organization", None)
            .await
            .json()["name"],
        "Acme Global"
    );
}

#[tokio::test]
async fn the_organization_cap_is_private_and_patched_independently() {
    let org = Org::new().await;
    let (_, member) = org.user("member@example.com", OrgRole::Member).await;
    let (other, _) = testing::create_organization(&org.app.pool, "globex").await;
    let user = testing::insert_user(
        &org.app.pool,
        other,
        "owner@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let other_owner = common::session_for(&org.app.pool, other, user).await;
    let path = "/v1/organization";
    let patch = |token, body| org.call(token, "PATCH", path, Some(body));
    let read = |token| org.call(token, "GET", path, None);

    let changed = patch(&org.owner, json!({"outreach_daily_cap": 1})).await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    assert_eq!(changed.json()["name"], "acme");
    assert_eq!(changed.json()["outreach_daily_cap"], 1);
    assert_eq!(read(&other_owner).await.json()["outreach_daily_cap"], 40);

    let renamed = patch(&org.owner, json!({"name": "New name"})).await;
    assert_eq!(renamed.json()["outreach_daily_cap"], 1);
    let both = patch(
        &org.owner,
        json!({"name": "  Both  ", "outreach_daily_cap": 200}),
    )
    .await;
    assert_eq!(both.status, 200, "{}", both.text);
    assert_eq!(both.json()["name"], "Both");
    assert_eq!(both.json()["outreach_daily_cap"], 200);
    assert_eq!(read(&org.owner).await.json(), both.json());
    assert_eq!(
        patch(&member, json!({"outreach_daily_cap": 5}))
            .await
            .status,
        403
    );
    let mut visible = both.json();
    visible
        .as_object_mut()
        .unwrap()
        .remove("outreach_daily_cap");
    assert_eq!(read(&member).await.json(), visible);
    assert_eq!(read(&other_owner).await.json()["outreach_daily_cap"], 40);
    assert_eq!(read(&org.owner).await.json(), both.json());
}

#[tokio::test]
async fn the_organization_rejects_invalid_patches_atomically() {
    let org = Org::new().await;
    let path = "/v1/organization";
    let before = org.call(&org.owner, "GET", path, None).await.json();
    for cap in [0, 201] {
        assert_validation(
            &org.call(
                &org.owner,
                "PATCH",
                path,
                Some(json!({"name": "New", "outreach_daily_cap": cap})),
            )
            .await,
            "/outreach_daily_cap",
            "outreach_daily_cap.out_of_range",
        );
    }
    for body in [
        json!(null),
        json!({}),
        json!({"name": "A\0B", "outreach_daily_cap": 10}),
        json!(["New name", 10]),
        json!({"name": null, "outreach_daily_cap": 10}),
        json!({"name": "  ", "outreach_daily_cap": 10}),
        json!({"name": "New", "outreach_daily_cap": null}),
        json!({"outreach_daily_cap": -1}),
        json!({"outreach_daily_cap": 1.5}),
        json!({"outreach_daily_cap": "40"}),
        json!({"outreach_daily_cap": 32768}),
        json!({"outreach_daily_cap": 10, "slug": "other"}),
        json!({"outreach_daily_cap": 10, "unknown": true}),
    ] {
        let response = org
            .call(&org.owner, "PATCH", path, Some(body.clone()))
            .await;
        assert_eq!(response.status, 422, "{body}: {}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:validation-failed"
        );
        if body["name"] == "A\0B" {
            assert_eq!(response.json()["errors"][0]["pointer"], "/name");
        }
        assert_eq!(
            org.call(&org.owner, "GET", path, None).await.json(),
            before,
            "{body}"
        );
    }
}

#[tokio::test]
async fn the_role_matrix_is_published_read_only() {
    let org = Org::new().await;
    let roles = org.call(&org.owner, "GET", "/v1/roles", None).await;
    assert_eq!(roles.status, 200, "{}", roles.text);
    let roles = roles.json();
    assert_eq!(
        roles["organization_roles"],
        json!([{ "id": "owner" }, { "id": "admin" }, { "id": "member" }])
    );
    assert_eq!(
        roles["business_unit_roles"],
        json!([
            { "id": "recruiter", "edition": "community" },
            { "id": "hiring_manager", "edition": "community" },
            { "id": "interviewer", "edition": "community" },
            { "id": "client_reviewer", "edition": "enterprise" },
        ])
    );
    let permissions = roles["permissions"].as_array().unwrap();
    assert_eq!(permissions.len(), 45);
    for (id, roles, grants) in [
        (
            "outreach.manage",
            json!(["recruiter"]),
            json!(["admin", "recruiter"]),
        ),
        (
            "outreach.read",
            json!(["recruiter", "hiring_manager"]),
            json!(["admin", "recruiter", "hiring_manager"]),
        ),
    ] {
        let permission = permissions.iter().find(|p| p["id"] == id).unwrap();
        assert_eq!(
            permission,
            &json!({
                "id": id, "scope": "business_unit",
                "organization_roles": ["owner", "admin"],
                "business_unit_roles": roles, "api_key_grants": grants,
            })
        );
    }
    assert_eq!(
        permissions
            .iter()
            .find(|p| p["id"] == "spam.review")
            .unwrap(),
        &json!({
            "id": "spam.review", "scope": "business_unit",
            "organization_roles": ["owner", "admin"],
            "business_unit_roles": ["recruiter"], "api_key_grants": [],
        })
    );
    for (id, roles) in [
        ("interviews.read", json!(["recruiter", "hiring_manager"])),
        ("interviews.manage", json!(["recruiter"])),
        ("spam.review", json!(["recruiter"])),
    ] {
        let permission = permissions.iter().find(|p| p["id"] == id).unwrap();
        assert_eq!(
            permission,
            &json!({
                "id": id, "scope": "business_unit",
                "organization_roles": ["owner", "admin"],
                "business_unit_roles": roles, "api_key_grants": [],
            })
        );
    }
    assert_eq!(
        permissions[0],
        json!({
            "id": "organization.read", "scope": "organization",
            "organization_roles": ["owner", "admin", "member"],
            "business_unit_roles": ["recruiter", "hiring_manager", "interviewer", "client_reviewer"],
            "api_key_grants": ["admin", "recruiter", "hiring_manager", "interviewer"],
        })
    );
    let pii = permissions
        .iter()
        .find(|p| p["id"] == "candidates.pii.read")
        .unwrap();
    assert_eq!(pii["scope"], "business_unit");
    assert_eq!(
        pii["business_unit_roles"],
        json!(["recruiter", "hiring_manager"])
    );
    for (id, roles, grants) in [
        (
            "applications.read",
            json!(["recruiter", "hiring_manager", "client_reviewer"]),
            json!(["admin", "recruiter", "hiring_manager"]),
        ),
        (
            "applications.manage",
            json!(["recruiter", "hiring_manager"]),
            json!(["admin", "recruiter", "hiring_manager"]),
        ),
        (
            "assessments.read",
            json!(["recruiter", "hiring_manager"]),
            json!(["admin", "recruiter", "hiring_manager"]),
        ),
        (
            "assessments.manage",
            json!(["recruiter"]),
            json!(["admin", "recruiter"]),
        ),
    ] {
        let permission = permissions
            .iter()
            .find(|permission| permission["id"] == id)
            .unwrap();
        assert_eq!(
            permission,
            &json!({
                "id": id,
                "scope": "business_unit",
                "organization_roles": ["owner", "admin"],
                "business_unit_roles": roles,
                "api_key_grants": grants,
            })
        );
    }
    // Consent and privacy spec §7.10: owners and admins; never an API key for `privacy.manage`.
    let privacy = |id: &str| permissions.iter().find(|p| p["id"] == id).unwrap().clone();
    assert_eq!(
        privacy("privacy.read"),
        json!({
            "id": "privacy.read", "scope": "organization",
            "organization_roles": ["owner", "admin"], "business_unit_roles": [],
            "api_key_grants": ["admin"],
        })
    );
    assert_eq!(
        privacy("privacy.manage")["organization_roles"],
        json!(["owner", "admin"])
    );
    assert_eq!(privacy("privacy.manage")["api_key_grants"], json!([]));
    // Async screening spec §7.1: `messaging.manage` holds provider secrets, so owners and admins
    // only and never a key; `screening.read` never reaches a client reviewer.
    assert_eq!(
        privacy("messaging.manage"),
        json!({
            "id": "messaging.manage", "scope": "organization",
            "organization_roles": ["owner", "admin"], "business_unit_roles": [],
            "api_key_grants": [],
        })
    );
    assert_eq!(
        privacy("screening.read"),
        json!({
            "id": "screening.read", "scope": "business_unit",
            "organization_roles": ["owner", "admin"],
            "business_unit_roles": ["recruiter", "hiring_manager"],
            "api_key_grants": ["admin", "recruiter", "hiring_manager"],
        })
    );
    // `screening.manage` is an attested human act: owners and admins only, and never a key.
    assert_eq!(
        privacy("screening.manage"),
        json!({
            "id": "screening.manage", "scope": "business_unit",
            "organization_roles": ["owner", "admin"], "business_unit_roles": [],
            "api_key_grants": [],
        })
    );
    let sso = permissions
        .iter()
        .find(|p| p["id"] == "sso.manage")
        .unwrap();
    assert_eq!(
        *sso,
        json!({
            "id": "sso.manage", "scope": "organization",
            "organization_roles": ["owner"], "business_unit_roles": [],
            "api_key_grants": [],
        })
    );

    // A member who is only a client reviewer may not read it; one with no membership may.
    let (reviewer, reviewer_token) = org.user("reviewer@example.com", OrgRole::Member).await;
    testing::insert_membership(
        &org.app.pool,
        org.id,
        reviewer,
        org.first_unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    assert_eq!(
        org.call(&reviewer_token, "GET", "/v1/roles", None)
            .await
            .status,
        403
    );
    let (_, plain) = org.user("plain@example.com", OrgRole::Member).await;
    assert_eq!(org.call(&plain, "GET", "/v1/roles", None).await.status, 200);
    let edited = org
        .call(&org.owner, "PUT", "/v1/roles", Some(json!({})))
        .await;
    assert_eq!(edited.status, 405, "{}", edited.text);
}
