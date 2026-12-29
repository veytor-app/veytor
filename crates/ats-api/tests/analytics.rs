//! The dashboard and drill-down operations (analytics spec §7.2 and §7.9, §9 S1): permissions
//! and units, the period, the response, masking, paging. The numbers
//! are compared with the reference fold in `ats-core`.

mod common;

use std::sync::Arc;

use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::{BusinessUnitId, CandidateId, JobId, OrganizationId};
use ats_core::jobs::{JobStatus, testing as jobs_testing};
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, TestResponse, call};

struct World {
    app: AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    job: String,
    owner: String,
}

impl World {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let (org, unit) = testing::create_organization(&app.pool, "analytics").await;
        let owner =
            testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, org, owner).await;
        let mut world = Self {
            app,
            org,
            unit,
            job: String::new(),
            owner,
        };
        world.job = world.open_job(unit).await;
        world
    }

    /// The ID of a new open job of the unit.
    async fn open_job(&self, unit: BusinessUnitId) -> String {
        let job = call(
            &self.app.router,
            "POST",
            &format!("/v1/business-units/{unit}/jobs"),
            &self.owner,
            Some(json!({"title": "Engineer"})),
        )
        .await;
        assert_eq!(job.status, 201, "{}", job.text);
        let job = job.json()["id"].as_str().unwrap().to_owned();
        jobs_testing::set_job_status(
            &self.app.pool,
            JobId::from_uuid(Uuid::parse_str(&job).unwrap()),
            JobStatus::Open,
            common::start_time(),
        )
        .await;
        job
    }

    /// A candidate with an application to the job, created through the API at the test clock.
    async fn apply(&self, number: usize) -> (Value, Value) {
        let scope = format!("/v1/business-units/{}", self.unit);
        let candidate = call(
            &self.app.router,
            "POST",
            &format!("{scope}/candidates"),
            &self.owner,
            Some(json!({
                "full_name": format!("Candidate {number}"),
                "email": format!("candidate-{number}@example.com"),
            })),
        )
        .await;
        assert_eq!(candidate.status, 201, "{}", candidate.text);
        let application = call(
            &self.app.router,
            "POST",
            &format!("{scope}/jobs/{}/applications", self.job),
            &self.owner,
            Some(json!({"candidate_id": candidate.json()["id"]})),
        )
        .await;
        assert_eq!(application.status, 201, "{}", application.text);
        (candidate.json(), application.json())
    }

    async fn get(&self, session: &str, path: &str) -> TestResponse {
        call(&self.app.router, "GET", path, session, None).await
    }

    async fn member(&self, email: &str, role: BusinessUnitRole, unit: BusinessUnitId) -> String {
        let user =
            testing::insert_user(&self.app.pool, self.org, email, OrgRole::Member, None).await;
        testing::insert_membership(&self.app.pool, self.org, user, unit, role).await;
        common::session_for(&self.app.pool, self.org, user).await
    }

    /// The period around the test clock, which the applications are created at.
    fn period(&self) -> String {
        let day = common::start_time()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
        format!("from={day}&to={day}")
    }
}

fn widget<'a>(dashboard: &'a Value, key: &str) -> &'a Value {
    dashboard["widgets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|widget| widget["key"] == key)
        .unwrap_or_else(|| panic!("widget {key} in {dashboard}"))
}

#[tokio::test]
async fn a_dashboard_answers_its_widgets_from_live_data() {
    let world = World::new().await;
    world.apply(1).await;
    world.apply(2).await;
    let path = format!("/v1/analytics/dashboards/executive?{}", world.period());

    let response = world.get(&world.owner, &path).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    assert_eq!(body["dashboard"], "executive");
    assert!(body["as_of"].is_string());
    assert_eq!(body["business_unit_ids"], json!([world.unit.to_string()]));
    assert_eq!(widget(&body, "open_jobs")["value"], 1);
    assert_eq!(widget(&body, "applications_received")["value"], 2);
    assert_eq!(
        widget(&body, "time_to_hire"),
        &json!({"kind": "duration", "key": "time_to_hire", "unit": "days",
                "median": null, "mean": null, "count": 0})
    );
    assert_eq!(
        widget(&body, "funnel")["bars"][0],
        json!({"key": "applied", "reached": 2, "passthrough_rate": "0.00"})
    );

    // The cohort reads creation transitions, so each carries its application's creation time.
    let mut tx = world.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (creations, matching): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE t.moved_at = a.created_at) \
         FROM stage_transitions t JOIN applications a ON a.id = t.application_id \
         WHERE t.from_stage_id IS NULL",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!((creations, matching), (2, 2));
    tx.rollback().await.unwrap();

    // A change committed before a request is in its answer.
    world.apply(3).await;
    let body = world.get(&world.owner, &path).await.json();
    assert_eq!(widget(&body, "applications_received")["value"], 3);

    for dashboard in ["jobs_funnel", "sourcing", "talent_privacy"] {
        let response = world
            .get(
                &world.owner,
                &format!("/v1/analytics/dashboards/{dashboard}"),
            )
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }
    let body = world
        .get(
            &world.owner,
            &format!(
                "/v1/analytics/dashboards/jobs_funnel?job_id={}&{}",
                world.job,
                world.period()
            ),
        )
        .await
        .json();
    assert_eq!(widget(&body, "funnel")["bars"][0]["reached"], 3);
    assert!(widget(&body, "funnel")["bars"][0]["stage_id"].is_string());
}

#[tokio::test]
async fn units_periods_and_permissions_follow_the_spec() {
    let world = World::new().await;
    let other_unit = testing::create_business_unit(&world.app.pool, world.org, "Second unit").await;
    let recruiter = world
        .member(
            "recruiter@example.com",
            BusinessUnitRole::Recruiter,
            world.unit,
        )
        .await;
    let interviewer = world
        .member(
            "interviewer@example.com",
            BusinessUnitRole::Interviewer,
            world.unit,
        )
        .await;
    let executive = "/v1/analytics/dashboards/executive";

    let response = world.get(&recruiter, executive).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json()["business_unit_ids"],
        json!([world.unit.to_string()])
    );
    for (session, path) in [
        (
            &recruiter,
            format!("{executive}?business_unit_id={other_unit}"),
        ),
        (&interviewer, executive.to_owned()),
        (
            &recruiter,
            "/v1/analytics/dashboards/talent_privacy".to_owned(),
        ),
        (
            &recruiter,
            format!(
                "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=applied&business_unit_id={other_unit}"
            ),
        ),
    ] {
        let response = world.get(session, &path).await;
        assert_eq!(response.status, 403, "{path}: {}", response.text);
    }
    for path in [
        format!("{executive}?business_unit_id={}", Uuid::new_v4()),
        "/v1/analytics/dashboards/salaries".to_owned(),
        format!(
            "/v1/analytics/dashboards/jobs_funnel?job_id={}",
            Uuid::new_v4()
        ),
        // The job is not in the units the request names.
        format!(
            "/v1/analytics/dashboards/jobs_funnel?job_id={}&business_unit_id={other_unit}",
            world.job
        ),
    ] {
        let response = world.get(&world.owner, &path).await;
        assert_eq!(response.status, 404, "{path}: {}", response.text);
    }
    for query in [
        "from=2026-02-02&to=2026-02-01",
        "from=2024-01-01&to=2025-01-01",
        "from=1999-12-31&to=2000-01-01",
        "to=9999-01-01",
    ] {
        let path = format!("{executive}?{query}");
        world.get(&world.owner, &path).await.assert_problem(
            "urn:talvoro:problem:analytics-period-invalid",
            "Invalid Analytics Period",
            422,
            executive,
        );
    }
    for query in [
        "from=yesterday",
        "business_unit_id=unit",
        "from=2026-01-01&from=2026-01-02",
        &format!("job_id={}", world.job),
    ] {
        let response = world
            .get(&world.owner, &format!("{executive}?{query}"))
            .await;
        assert_eq!(response.status, 400, "{query}: {}", response.text);
    }
    for query in [
        "dashboard=executive&widget=funnel",
        "dashboard=executive&widget=hires&bar=applied",
        "dashboard=executive&widget=funnel&bar=hired&measure=moved_on",
        "dashboard=talent_privacy&widget=consents&bar=ai_scoring",
        "dashboard=sourcing&widget=sources&bar=nowhere&measure=hires",
        "dashboard=executive&widget=funnel&bar=applied&cursor=broken",
    ] {
        let response = world
            .get(&world.owner, &format!("/v1/analytics/drilldown?{query}"))
            .await;
        assert_eq!(response.status, 400, "{query}: {}", response.text);
    }
}

/// Board correction 1 of ADR 0021: a key is bound to its unit, so another unit of its own
/// organization does not exist for it, where a user gets `403`.
#[tokio::test]
async fn a_key_bound_to_one_unit_does_not_find_another() {
    let world = World::new().await;
    let other_unit = testing::create_business_unit(&world.app.pool, world.org, "Second unit").await;
    let created = call(
        &world.app.router,
        "POST",
        "/v1/api-keys",
        &world.owner,
        Some(json!({
            "name": "Unit key",
            "grant": { "role": "recruiter", "business_unit_id": world.unit },
        })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let authorization = format!("Bearer {}", created.json()["key"].as_str().unwrap());

    for path in [
        "/v1/analytics/dashboards/executive?",
        "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=applied&",
    ] {
        for (unit, status) in [(world.unit, 200), (other_unit, 404)] {
            let request = Request::builder()
                .uri(format!("{path}business_unit_id={unit}"))
                .header("authorization", &authorization)
                .body(Body::empty())
                .unwrap();
            let response = common::send(&world.app.router, request).await;
            assert_eq!(response.status, status, "{path}{unit}: {}", response.text);
        }
    }
}

/// An archived unit is covered only for a caller with `business_units.manage` (spec §6.1),
/// except by `talent_privacy`, which covers the whole organization.
#[tokio::test]
async fn an_archived_unit_is_hidden_from_its_members() {
    let mut world = World::new().await;
    let (open, open_job) = (world.unit, world.job.clone());
    let closed = testing::create_business_unit(&world.app.pool, world.org, "Closed unit").await;
    world.unit = closed;
    world.job = world.open_job(closed).await;
    let (_, hidden) = world.apply(1).await;
    let closed_job = world.job.clone();
    (world.unit, world.job) = (open, open_job);

    let user = testing::insert_user(
        &world.app.pool,
        world.org,
        "both@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    for unit in [open, closed] {
        testing::insert_membership(
            &world.app.pool,
            world.org,
            user,
            unit,
            BusinessUnitRole::Recruiter,
        )
        .await;
    }
    let both = common::session_for(&world.app.pool, world.org, user).await;
    let only_closed = world
        .member("closed@example.com", BusinessUnitRole::Recruiter, closed)
        .await;
    let outsider = world
        .member("outsider@example.com", BusinessUnitRole::Interviewer, open)
        .await;

    let response = call(
        &world.app.router,
        "POST",
        &format!("/v1/business-units/{closed}/archive"),
        &world.owner,
        None,
    )
    .await;
    assert!(response.status.is_success(), "{}", response.text);

    let executive = format!("/v1/analytics/dashboards/executive?{}", world.period());
    let drilldown = format!(
        "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=applied&{}",
        world.period()
    );

    let body = world.get(&both, &executive).await.json();
    assert_eq!(body["business_unit_ids"], json!([open.to_string()]));
    assert_eq!(widget(&body, "applications_received")["value"], 0);
    let page = world.get(&both, &drilldown).await;
    assert_eq!(page.status, 200, "{}", page.text);
    assert_eq!(page.json()["total"], 0);
    assert_eq!(page.json()["items"], json!([]));

    for path in [&executive, &drilldown] {
        for named in [
            format!("{path}&business_unit_id={closed}"),
            format!("{path}&business_unit_id={open}&business_unit_id={closed}"),
        ] {
            for session in [&both, &only_closed, &outsider] {
                let response = world.get(session, &named).await;
                assert_eq!(response.status, 404, "{named}: {}", response.text);
            }
        }
        let response = world.get(&only_closed, path).await;
        assert_eq!(response.status, 403, "{path}: {}", response.text);
    }
    let response = world
        .get(
            &both,
            &format!("/v1/analytics/dashboards/jobs_funnel?job_id={closed_job}"),
        )
        .await;
    assert_eq!(response.status, 404, "{}", response.text);

    for path in [
        executive.clone(),
        format!("{executive}&business_unit_id={closed}"),
    ] {
        let body = world.get(&world.owner, &path).await.json();
        assert!(
            body["business_unit_ids"]
                .as_array()
                .unwrap()
                .contains(&json!(closed.to_string())),
            "{body}"
        );
        assert_eq!(widget(&body, "applications_received")["value"], 1);
    }
    for path in [
        drilldown.clone(),
        format!("{drilldown}&business_unit_id={closed}"),
    ] {
        let page = world.get(&world.owner, &path).await.json();
        assert_eq!(page["items"][0]["application_id"], hidden["id"], "{page}");
    }
    let body = world
        .get(&world.owner, "/v1/analytics/dashboards/talent_privacy")
        .await
        .json();
    assert!(
        body["business_unit_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(closed.to_string())),
        "{body}"
    );
}

/// Masks every name.
#[derive(Debug)]
struct MaskEverything;

impl PiiMasker for MaskEverything {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        _field: PiiField,
        _value: &str,
    ) -> FieldView {
        FieldView::Masked
    }
}

#[tokio::test]
async fn the_drilldown_masks_names_as_the_board_does_and_pages_through_ties() {
    let world = World::new().await;
    let mut expected = Vec::new();
    let mut anonymized = String::new();
    for number in 0..5 {
        // The manual clock does not move, so all five tie on `event_at`.
        let (candidate, application) = world.apply(number).await;
        expected.push(application["id"].as_str().unwrap().to_owned());
        if number == 0 {
            anonymized = candidate["id"].as_str().unwrap().to_owned();
        }
    }
    expected.sort();
    testing::anonymize_candidate(
        &world.app.pool,
        CandidateId::from_uuid(Uuid::parse_str(&anonymized).unwrap()),
        common::start_time(),
    )
    .await;

    let base = format!(
        "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=applied&limit=2&{}",
        world.period()
    );
    let mut path = base.clone();
    let mut listed = Vec::new();
    let mut names = Vec::new();
    loop {
        let response = world.get(&world.owner, &path).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let page = response.json();
        assert_eq!(page["total"], 5);
        for item in page["items"].as_array().unwrap() {
            listed.push(item["application_id"].as_str().unwrap().to_owned());
            names.push((
                item["candidate"]["id"].as_str().unwrap().to_owned(),
                item["candidate"]["display_name"].clone(),
                item["candidate"]["anonymized"].clone(),
            ));
        }
        let Some(cursor) = page["next_cursor"].as_str() else {
            break;
        };
        path = format!("{base}&cursor={cursor}");
    }
    assert_eq!(listed, expected);
    for (candidate, name, erased) in &names {
        assert_eq!(name.is_null(), *candidate == anonymized, "{candidate}");
        assert_eq!(erased, &json!(*candidate == anonymized));
    }

    let masked = world.app.router_with_masker(Arc::new(MaskEverything));
    let response = call(&masked, "GET", &base, &world.owner, None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    for item in response.json()["items"].as_array().unwrap() {
        assert!(item["candidate"]["display_name"].is_null(), "{item}");
    }
    assert!(!response.text.contains("Candidate "), "{}", response.text);
}

#[tokio::test]
async fn the_interview_and_offer_dashboards_keep_their_shape() {
    let world = World::new().await;
    let shape = async |path: String| {
        let response = world.get(&world.owner, &path).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["widgets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|widget| {
                let text = |name: &str| widget[name].as_str().unwrap_or_default().to_owned();
                (text("key"), text("kind"), text("unit"))
            })
            .collect::<Vec<_>>()
    };
    let expected = |widgets: &[(&str, &str, &str)]| {
        widgets
            .iter()
            .map(|(key, kind, unit)| ((*key).to_owned(), (*kind).to_owned(), (*unit).to_owned()))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        shape("/v1/analytics/dashboards/interviews?feedback_sla_hours=336".to_owned()).await,
        expected(&[
            ("interviews_booked", "kpi", "count"),
            ("interviews_held", "kpi", "count"),
            ("interviews_cancelled", "breakdown", ""),
            ("link_to_booking", "duration", "hours"),
            ("links_expired_rate", "kpi", "percent"),
            ("feedback_requested", "kpi", "count"),
            ("feedback_latency", "duration", "hours"),
            ("feedback_within_sla_rate", "kpi", "percent"),
            ("feedback_overdue", "kpi", "count"),
            ("feedback_by_job", "breakdown", ""),
        ])
    );
    assert_eq!(
        shape("/v1/analytics/dashboards/offers".to_owned()).await,
        expected(&[
            ("offer_acceptance_rate", "kpi", "percent"),
            ("offer_funnel", "funnel", ""),
            ("offer_outcomes", "breakdown", ""),
            ("decline_reasons", "breakdown", ""),
            ("approval_time", "duration", "hours"),
            ("time_to_answer", "duration", "days"),
        ])
    );
    let executive = shape("/v1/analytics/dashboards/executive".to_owned()).await;
    assert!(executive.contains(&expected(&[("offer_acceptance_rate", "kpi", "percent")])[0]));
    let sourcing = shape("/v1/analytics/dashboards/sourcing".to_owned()).await;
    assert_eq!(
        sourcing,
        expected(&[
            ("sources", "breakdown", ""),
            ("job_boards", "breakdown", ""),
            ("hires_by_source", "breakdown", ""),
        ])
    );

    for (query, status) in [
        ("interviews?feedback_sla_hours=0", 422),
        ("interviews?feedback_sla_hours=337", 422),
        ("interviews?feedback_sla_hours=1.5", 400),
        ("offers?feedback_sla_hours=48", 400),
    ] {
        let response = world
            .get(&world.owner, &format!("/v1/analytics/dashboards/{query}"))
            .await;
        assert_eq!(response.status, status, "{query}: {}", response.text);
    }
}

/// The drill-down of the offer funnel and of the job boards: what it takes and refuses. The
/// numbers are compared with the dashboards in `ats-core`.
#[tokio::test]
async fn the_offer_funnel_and_job_boards_are_drillable() {
    let world = World::new().await;
    for (query, status) in [
        ("dashboard=offers&widget=offer_funnel&bar=created", 200),
        (
            "dashboard=offers&widget=offer_funnel&bar=sent&measure=did_not_move_on",
            200,
        ),
        (
            "dashboard=offers&widget=offer_funnel&bar=accepted&measure=moved_on",
            400,
        ),
        ("dashboard=offers&widget=offer_outcomes&bar=accepted", 400),
        (
            "dashboard=sourcing&widget=job_boards&bar=indeed&measure=applications",
            200,
        ),
        (
            "dashboard=sourcing&widget=job_boards&bar=(unknown)&measure=hires",
            200,
        ),
        (
            "dashboard=sourcing&widget=job_boards&bar=Not%20a%20board&measure=hires",
            400,
        ),
        (
            "dashboard=interviews&widget=feedback_by_job&bar=applied",
            400,
        ),
    ] {
        let response = world
            .get(&world.owner, &format!("/v1/analytics/drilldown?{query}"))
            .await;
        assert_eq!(response.status, status, "{query}: {}", response.text);
        if status == 200 {
            assert_eq!(response.json()["total"], 0, "{query}");
        }
    }
}
