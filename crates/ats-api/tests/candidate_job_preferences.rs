//! Job preferences in the candidate contract (talent pool spec §5.3, §7.4): the pay and contract
//! types staff record for a candidate, their validation, export, audit row, and tenant scope.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::testing;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use tokio::sync::Barrier;

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    /// A `US` unit.
    us_unit: BusinessUnitId,
    /// A `DE` unit.
    de_unit: BusinessUnitId,
    owner: String,
}

impl Org {
    async fn new() -> Self {
        Self::with_app(AuthApp::new().await).await
    }

    async fn with_app(app: AuthApp) -> Self {
        common::assert_rls_applies(&app.pool).await;
        let (id, us_unit) = testing::create_organization(&app.pool, "acme").await;
        let de_unit = testing::create_business_unit(&app.pool, id, "Acme Deutschland").await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            us_unit,
            de_unit,
            owner,
        }
    }

    /// A member with `role` in `unit`, signed in.
    async fn member(&self, email: &str, unit: BusinessUnitId, role: BusinessUnitRole) -> String {
        let user =
            testing::insert_user(&self.app.pool, self.id, email, OrgRole::Member, None).await;
        testing::insert_membership(&self.app.pool, self.id, user, unit, role).await;
        common::session_for(&self.app.pool, self.id, user).await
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

    async fn create(&self, unit: BusinessUnitId, body: Value) -> TestResponse {
        self.call(
            &self.owner,
            "POST",
            &format!("/v1/business-units/{unit}/candidates"),
            Some(body),
        )
        .await
    }

    async fn created(&self, unit: BusinessUnitId, body: Value) -> Value {
        let response = self.create(unit, body).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()
    }
}

fn uri(unit: BusinessUnitId, candidate: &Value) -> String {
    format!(
        "/v1/business-units/{unit}/candidates/{}",
        candidate["id"].as_str().unwrap()
    )
}

fn assert_validation(response: &TestResponse, pointer: &str, code: &str) {
    assert_eq!(response.status, 422, "{}", response.text);
    let body = response.json();
    assert_eq!(body["type"], "urn:talvoro:problem:validation-failed");
    assert!(
        body["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["pointer"] == pointer && e["code"] == code),
        "{pointer} {code}: {body}"
    );
}

fn stated() -> Value {
    json!({
        "desired_pay": { "min_cents": 9_000_000, "currency": "EUR", "period": "year" },
        "contract_types": ["contractor", "full_time"],
    })
}

fn nothing() -> Value {
    json!({ "desired_pay": null, "contract_types": [] })
}

impl Org {
    /// Reads across tenants, to see what the writes left behind.
    async fn raw(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    async fn patch(&self, path: &str, body: Value) -> Value {
        let response = self.call(&self.owner, "PATCH", path, Some(body)).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    async fn get(&self, path: &str) -> Value {
        let response = self.call(&self.owner, "GET", path, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    async fn update_audits(&self) -> Vec<Value> {
        let mut tx = self.raw().await;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT details::text FROM audit_logs WHERE action = 'candidate.updated'
             ORDER BY occurred_at, id",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        rows.iter()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect()
    }
}

#[tokio::test]
async fn preferences_are_created_changed_kept_and_cleared() {
    let org = Org::new().await;
    let without = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "email": "ana@example.com" }),
        )
        .await;
    assert_eq!(without["job_preferences"], nothing());

    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    assert_eq!(created["job_preferences"], stated());
    let path = uri(org.us_unit, &created);
    assert_eq!(org.get(&path).await["job_preferences"], stated());
    let list = org
        .get(&format!("/v1/business-units/{}/candidates", org.us_unit))
        .await;
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["job_preferences"] == stated()),
        "{list}"
    );

    // Omitted keeps the stored value.
    let renamed = org.patch(&path, json!({ "full_name": "Bo Li" })).await;
    assert_eq!(renamed["job_preferences"], stated());

    // A null pay clears the pay and keeps the contract types sent beside it.
    let cleared = json!({ "desired_pay": null, "contract_types": ["full_time"] });
    let changed = org
        .patch(&path, json!({ "job_preferences": cleared }))
        .await;
    assert_eq!(changed["job_preferences"], cleared);
    assert_eq!(org.get(&path).await["job_preferences"], cleared);

    let emptied = org
        .patch(&path, json!({ "job_preferences": nothing() }))
        .await;
    assert_eq!(emptied["job_preferences"], nothing());
}

#[tokio::test]
async fn each_bad_value_is_refused_with_its_code_and_stores_nothing() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    let path = uri(org.us_unit, &created);
    let pay = |min_cents: i64, currency: &str| {
        json!({
            "desired_pay": { "min_cents": min_cents, "currency": currency, "period": "month" },
            "contract_types": [],
        })
    };
    for bad in [
        pay(-1, "USD"),
        pay(100_000_000_001, "USD"),
        pay(1, "XXX"),
        pay(1, "usd"),
    ] {
        let response = org
            .call(
                &org.owner,
                "PATCH",
                &path,
                Some(json!({ "job_preferences": bad })),
            )
            .await;
        assert_validation(
            &response,
            "/job_preferences/desired_pay",
            "job_preferences.pay_invalid",
        );
        let response = org
            .create(
                org.us_unit,
                json!({ "full_name": "Cy", "email": "cy@example.com", "job_preferences": bad }),
            )
            .await;
        assert_validation(
            &response,
            "/job_preferences/desired_pay",
            "job_preferences.pay_invalid",
        );
    }
    // `clt` is a contract type of the Brazilian pack, not of the unit's.
    let foreign = json!({ "desired_pay": null, "contract_types": ["full_time", "clt"] });
    let response = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "job_preferences": foreign })),
        )
        .await;
    assert_validation(
        &response,
        "/job_preferences/contract_types",
        "job_preferences.contract_type_not_in_pack",
    );
    assert_eq!(org.get(&path).await["job_preferences"], stated());

    // Both bounds of the pay are accepted.
    for min_cents in [0, 100_000_000_000] {
        let body = org
            .patch(&path, json!({ "job_preferences": pay(min_cents, "USD") }))
            .await;
        assert_eq!(
            body["job_preferences"]["desired_pay"]["min_cents"],
            min_cents
        );
    }

    // The candidate's country selects the pack before the unit's does.
    let brazilian = json!({ "desired_pay": null, "contract_types": ["clt", "pj", "clt"] });
    let moved = org
        .patch(
            &path,
            json!({ "country_code": "BR", "job_preferences": brazilian }),
        )
        .await;
    assert_eq!(
        moved["job_preferences"]["contract_types"],
        json!(["clt", "pj"])
    );
}

#[tokio::test]
async fn an_object_with_a_missing_member_is_refused_and_erases_nothing() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    let path = uri(org.us_unit, &created);

    for partial in [
        json!({ "contract_types": ["full_time"] }),
        json!({ "desired_pay": stated()["desired_pay"] }),
        json!({}),
    ] {
        let response = org
            .call(
                &org.owner,
                "PATCH",
                &path,
                Some(json!({ "job_preferences": partial })),
            )
            .await;
        assert_eq!(response.status, 422, "{partial}: {}", response.text);
        assert_eq!(
            org.get(&path).await["job_preferences"],
            stated(),
            "{partial}"
        );
    }
    assert!(org.update_audits().await.is_empty());
}

#[tokio::test]
async fn preferences_set_through_the_api_are_in_the_export() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    let response = org
        .call(
            &org.owner,
            "POST",
            &format!("{}/export", uri(org.us_unit, &created)),
            None,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let pool = &response.json()["talent_pool"];
    assert_eq!(
        pool["desired_pay"],
        stated()["desired_pay"],
        "{}",
        response.text
    );
    assert_eq!(pool["desired_contract_types"], stated()["contract_types"]);
}

#[tokio::test]
async fn the_audit_row_names_the_field_and_holds_no_value() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com" }),
        )
        .await;
    let path = uri(org.us_unit, &created);
    org.patch(&path, json!({ "job_preferences": stated() }))
        .await;
    // The same values again change nothing.
    org.patch(&path, json!({ "job_preferences": stated() }))
        .await;
    assert_eq!(
        org.update_audits().await,
        vec![json!({ "fields": ["job_preferences"] })]
    );

    let mut tx = org.raw().await;
    let refreshes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name = 'talent.refresh_profile'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(refreshes, 0);
}

#[tokio::test]
async fn another_organization_or_unit_can_neither_read_nor_write_preferences() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    let path = uri(org.us_unit, &created);
    let elsewhere = org
        .member("de@example.com", org.de_unit, BusinessUnitRole::Recruiter)
        .await;
    let (other, _) = testing::create_organization(&org.app.pool, "globex").await;
    let other_owner =
        testing::insert_user(&org.app.pool, other, "o@example.com", OrgRole::Owner, None).await;
    let other_owner = common::session_for(&org.app.pool, other, other_owner).await;
    let change = json!({ "job_preferences": nothing() });
    for (token, status) in [(&elsewhere, 403), (&other_owner, 404)] {
        for (method, body) in [("GET", None), ("PATCH", Some(change.clone()))] {
            let response = org.call(token, method, &path, body).await;
            assert_eq!(response.status, status, "{method}: {}", response.text);
            assert!(!response.text.contains("9000000"), "{}", response.text);
        }
    }
    assert_eq!(org.get(&path).await["job_preferences"], stated());
}

fn contract_types(types: &[&str]) -> Value {
    json!({ "job_preferences": { "desired_pay": null, "contract_types": types } })
}

#[tokio::test]
async fn stored_contract_types_survive_a_change_of_country_and_can_only_be_removed() {
    let org = Org::new().await;
    let american = json!(["full_time", "contractor"]);
    let mut body = contract_types(&["full_time", "contractor"]);
    body["full_name"] = json!("Bo");
    body["email"] = json!("bo@example.com");
    let by_candidate = org.created(org.us_unit, body.clone()).await;
    body["email"] = json!("cy@example.com");
    let by_unit = org.created(org.us_unit, body).await;

    // The candidate's own country changes, then the returned object is sent back.
    let path = uri(org.us_unit, &by_candidate);
    let moved = org.patch(&path, json!({ "country_code": "BR" })).await;
    assert_eq!(moved["job_preferences"]["contract_types"], american);
    let saved = org
        .patch(
            &path,
            json!({ "job_preferences": moved["job_preferences"] }),
        )
        .await;
    assert_eq!(saved["job_preferences"], moved["job_preferences"]);

    // The unit's country changes.
    org.patch(
        &format!("/v1/business-units/{}", org.us_unit),
        json!({ "country_code": "DE" }),
    )
    .await;
    let path = uri(org.us_unit, &by_unit);
    let kept = org.get(&path).await;
    assert_eq!(kept["job_preferences"]["contract_types"], american);
    let saved = org
        .patch(&path, json!({ "job_preferences": kept["job_preferences"] }))
        .await;
    assert_eq!(saved["job_preferences"], kept["job_preferences"]);

    // A type of another pack that is not stored is still refused.
    let refuse = async |body: Value| {
        let response = org.call(&org.owner, "PATCH", &path, Some(body)).await;
        assert_validation(
            &response,
            "/job_preferences/contract_types",
            "job_preferences.contract_type_not_in_pack",
        );
    };
    refuse(contract_types(&["full_time", "temporary"])).await;

    // A stored one can be removed, and is then no longer accepted.
    let removed = org.patch(&path, contract_types(&["full_time"])).await;
    assert_eq!(
        removed["job_preferences"]["contract_types"],
        json!(["full_time"])
    );
    refuse(contract_types(&["full_time", "contractor"])).await;
}

#[tokio::test]
async fn more_than_ten_contract_types_are_refused() {
    let org = Org::new().await;
    let mut body = contract_types(&[
        "full_time",
        "part_time",
        "temporary",
        "contractor",
        "internship",
    ]);
    body["full_name"] = json!("Bo");
    body["email"] = json!("bo@example.com");
    let created = org.created(org.us_unit, body).await;
    let path = uri(org.us_unit, &created);
    org.patch(&path, json!({ "country_code": "DE" })).await;
    let mut types = vec![
        "full_time",
        "part_time",
        "temporary",
        "contractor",
        "internship",
        "permanent",
        "fixed_term",
        "temporary_agency",
        "freelance",
    ];
    org.patch(&path, contract_types(&types)).await;
    org.patch(&path, json!({ "country_code": "BR" })).await;

    // Ten are kept, repeats not counted.
    types.extend(["clt", "clt"]);
    let ten = org.patch(&path, contract_types(&types)).await;
    types.push("pj");
    let response = org
        .call(&org.owner, "PATCH", &path, Some(contract_types(&types)))
        .await;

    assert_validation(
        &response,
        "/job_preferences/contract_types",
        "job_preferences.contract_types_too_many",
    );
    assert_eq!(
        org.get(&path).await["job_preferences"],
        ten["job_preferences"]
    );
}

fn saving(expected: Value, preferences: Value) -> Value {
    json!({ "expected_job_preferences": expected, "job_preferences": preferences })
}

#[tokio::test]
async fn a_save_over_preferences_the_caller_has_not_read_is_refused_and_changes_nothing() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    let path = uri(org.us_unit, &created);
    let mut reordered = stated();
    reordered["contract_types"] = json!(["full_time", "contractor"]);
    let mut raised = stated();
    raised["desired_pay"]["min_cents"] = json!(9_500_000);
    // Another order of the contract types is the same value.
    let saved = org.patch(&path, saving(reordered, raised.clone())).await;
    assert_eq!(saved["job_preferences"], raised);

    let before = org.get(&path).await;
    let audits = org.update_audits().await.len();
    let mut other_currency = raised.clone();
    other_currency["desired_pay"]["currency"] = json!("USD");
    let mut other_period = raised.clone();
    other_period["desired_pay"]["period"] = json!("month");
    let mut fewer = raised.clone();
    fewer["contract_types"] = json!(["contractor"]);
    for stale in [stated(), other_currency, other_period, fewer, nothing()] {
        // The precondition guards the whole request, so the name stays too.
        let mut body = saving(stale, nothing());
        body["full_name"] = json!("Another Name");
        let response = org.call(&org.owner, "PATCH", &path, Some(body)).await;
        assert_eq!(response.status, 409, "{}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:job-preferences-changed"
        );
        assert!(!response.text.contains("9500000"), "{}", response.text);
    }
    assert_eq!(org.get(&path).await, before);
    assert_eq!(org.update_audits().await.len(), audits);

    // Without the member the request checks nothing.
    let cleared = org
        .patch(&path, json!({ "job_preferences": nothing() }))
        .await;
    assert_eq!(cleared["job_preferences"], nothing());
}

/// Masks the job preferences of every caller, as the Enterprise masker does for a
/// `client_reviewer`.
#[derive(Debug)]
struct HidesPreferences;

impl PiiMasker for HidesPreferences {
    fn mask(&self, _: Viewer<'_>, _: BusinessUnitId, field: PiiField, value: &str) -> FieldView {
        match field {
            PiiField::JobPreferences => FieldView::Masked,
            _ => FieldView::Visible(value.to_owned()),
        }
    }
}

#[tokio::test]
async fn a_masked_caller_learns_nothing_from_the_precondition() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    let path = uri(org.us_unit, &created);
    let masked = org.app.router_with_masker(Arc::new(HidesPreferences));
    for expected in [stated(), nothing()] {
        let body = saving(expected, nothing());
        let response = call(&masked, "PATCH", &path, &org.owner, Some(body)).await;
        assert_eq!(response.status, 403, "{}", response.text);
    }
    assert_eq!(org.get(&path).await["job_preferences"], stated());
}

#[tokio::test]
async fn an_anonymized_candidate_answers_gone_to_a_precondition() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com" }),
        )
        .await;
    let id = CandidateId::from_uuid(created["id"].as_str().unwrap().parse().unwrap());
    testing::anonymize_candidate(&org.app.pool, id, common::start_time()).await;
    let path = uri(org.us_unit, &created);
    let body = saving(stated(), nothing());
    let response = org.call(&org.owner, "PATCH", &path, Some(body)).await;
    assert_eq!(response.status, 410, "{}", response.text);
}

#[tokio::test]
async fn of_two_saves_over_the_same_read_exactly_one_wins() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com", "job_preferences": stated() }),
        )
        .await;
    let path = uri(org.us_unit, &created);
    // Both requests wait for the candidate's row, then run one after the other.
    let mut blocker = org.raw().await;
    sqlx::query("SELECT id FROM candidates WHERE id = $1::uuid FOR UPDATE")
        .bind(created["id"].as_str().unwrap())
        .execute(&mut *blocker)
        .await
        .unwrap();
    let start = Arc::new(Barrier::new(2));
    let saves = ["full_time", "contractor"].map(|kept| {
        let (router, path, token) = (org.app.router.clone(), path.clone(), org.owner.clone());
        let start = start.clone();
        let mut preferences = stated();
        preferences["contract_types"] = json!([kept]);
        tokio::spawn(async move {
            start.wait().await;
            let body = saving(stated(), preferences);
            call(&router, "PATCH", &path, &token, Some(body)).await
        })
    });
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&org.app.pool)
            .await
            .unwrap();
            if waiting == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both saves wait for the row");
    blocker.rollback().await.unwrap();
    let mut statuses = Vec::new();
    for save in saves {
        statuses.push(save.await.unwrap().status.as_u16());
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);
    assert_eq!(org.update_audits().await.len(), 1);
}
