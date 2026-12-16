//! ATS-003 S2: the legal guardrail in the API (job requisitions spec §6.2, §6.3, §7.1, §7.3).
//!
//! - AC 3: every job response carries `compliance` (`rules_version`, `blocking`, `findings`),
//!   computed from the job's current content on every read; `GET
//!   /v1/countries/{country_code}/job-profile` gains `pay_transparency` and `rules_version`.
//! - AC 6: the pay and location findings of a job, through the API.
//!
//! ATS-003 S2b, AC 5: a knockout question about a protected characteristic blocks the job,
//! whatever its disqualifying answer.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    /// A `US` unit, paid in `USD`.
    unit: BusinessUnitId,
    owner: String,
}

impl Org {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        common::assert_rls_applies(&app.pool).await;
        let (id, unit) = testing::create_organization(&app.pool, "acme").await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            unit,
            owner,
        }
    }

    async fn call(&self, token: &str, method: &str, uri: &str, body: Option<Value>) -> Value {
        let response: TestResponse = call(&self.app.router, method, uri, token, body).await;
        assert!(
            response.status.is_success(),
            "{method} {uri}: {} {}",
            response.status,
            response.text
        );
        response.json()
    }

    fn jobs_uri(&self) -> String {
        format!("/v1/business-units/{}/jobs", self.unit)
    }

    fn job_uri(&self, job: &Value) -> String {
        format!("{}/{}", self.jobs_uri(), job["id"].as_str().unwrap())
    }

    async fn create(&self, body: Value) -> Value {
        self.call(&self.owner, "POST", &self.jobs_uri(), Some(body))
            .await
    }

    async fn patch(&self, job: &Value, body: Value) -> Value {
        self.call(&self.owner, "PATCH", &self.job_uri(job), Some(body))
            .await
    }
}

/// `(pointer, rule_id, severity)` of each finding of `job`, in order.
fn findings(job: &Value) -> Vec<(String, String, String)> {
    job["compliance"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["pointer"].as_str().unwrap().to_owned(),
                f["rule_id"].as_str().unwrap().to_owned(),
                f["severity"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn finding(pointer: &str, rule_id: &str, severity: &str) -> (String, String, String) {
    (pointer.to_owned(), rule_id.to_owned(), severity.to_owned())
}

async fn rules_version(app: &AuthApp, country: &str) -> String {
    let response = common::get(&app.router, &format!("/v1/countries/{country}/job-profile")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()["rules_version"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// AC 3: every job response carries the findings of the job's current content, and they follow
/// each edit.
#[tokio::test]
async fn every_job_response_carries_the_findings_of_its_current_content() {
    let org = Org::new().await;
    let version = rules_version(&org.app, "US").await;
    assert!(
        version.starts_with("jr1-") && version.len() == 20,
        "{version}"
    );

    let job = org
        .create(json!({
            "title": "Men only",
            "description": "Join us.\n😀 Must be a U.S. citizen.",
            "knockout_questions": [
                { "question": "Are you under 30 years old?", "disqualifying_answer": "yes" }
            ],
        }))
        .await;
    let compliance = &job["compliance"];
    assert_eq!(compliance["rules_version"], version.as_str());
    assert_eq!(compliance["blocking"], true);
    assert_eq!(
        findings(&job),
        [
            finding("/title", "generic.sex.preference", "block"),
            finding("/description", "us.citizenship.requirement", "warn"),
            finding(
                "/knockout_questions/0/question",
                "generic.knockout.age_bound",
                "warn"
            ),
            finding(
                "/knockout_questions/0/question",
                "generic.age.range",
                "warn"
            ),
            finding(
                "/location_subdivision_code",
                "us.location.subdivision_required",
                "block"
            ),
        ]
    );
    let title = &compliance["findings"][0];
    assert_eq!(
        title,
        &json!({
            "rule_id": "generic.sex.preference",
            "severity": "block",
            "category": "sex_or_gender",
            "code": "compliance.generic.sex.preference",
            "legal_reference": "ILO Convention No. 111 (1958), art. 1",
            "pointer": "/title",
            "start": 0,
            "end": 8,
            "excerpt": "Men only",
        })
    );
    // UTF-16 offsets: the emoji counts as two code units.
    let citizen = &compliance["findings"][1];
    assert_eq!(citizen["start"], 22);
    assert_eq!(citizen["end"], 34);
    assert_eq!(citizen["excerpt"], "U.S. citizen");
    // A location finding has no offsets and no excerpt.
    let location = compliance["findings"][4].as_object().unwrap();
    assert_eq!(location["category"], "location");
    for absent in ["start", "end", "excerpt"] {
        assert!(!location.contains_key(absent), "{absent}");
    }

    // Read, list, and the edits all recompute it.
    let read = org.call(&org.owner, "GET", &org.job_uri(&job), None).await;
    assert_eq!(read["compliance"], job["compliance"]);
    let list = org.call(&org.owner, "GET", &org.jobs_uri(), None).await;
    assert_eq!(list["items"][0]["compliance"], job["compliance"]);

    let edited = org
        .patch(
            &job,
            json!({
                "title": "Backend engineer",
                "location_subdivision_code": "US-CO",
            }),
        )
        .await;
    assert_eq!(
        findings(&edited),
        [
            finding("/description", "us.citizenship.requirement", "warn"),
            finding(
                "/knockout_questions/0/question",
                "generic.knockout.age_bound",
                "warn"
            ),
            finding(
                "/knockout_questions/0/question",
                "generic.age.range",
                "warn"
            ),
            finding("/salary_min_cents", "us.pay.range_required", "block"),
        ]
    );
    let clean = org
        .patch(
            &job,
            json!({
                "description": "Join us.",
                "knockout_questions": [],
                "salary_min_cents": 9_000_000,
                "salary_max_cents": 12_000_000,
                "salary_period": "year",
            }),
        )
        .await;
    assert_eq!(
        clean["compliance"],
        json!({ "rules_version": version, "blocking": false, "findings": [] })
    );
    let openings = org
        .call(
            &org.owner,
            "PUT",
            &format!("{}/openings", org.job_uri(&job)),
            Some(json!([{}, {}])),
        )
        .await;
    assert_eq!(openings["compliance"], clean["compliance"]);
}

/// Spec §7.3: the findings are the same for every reader with `jobs.read`.
#[tokio::test]
async fn every_reader_sees_the_same_findings() {
    let org = Org::new().await;
    let job = org
        .create(json!({ "title": "Digital native wanted" }))
        .await;
    let user = testing::insert_user(
        &org.app.pool,
        org.id,
        "interviewer@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &org.app.pool,
        org.id,
        user,
        org.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let interviewer = common::session_for(&org.app.pool, org.id, user).await;
    let read = org
        .call(&interviewer, "GET", &org.job_uri(&job), None)
        .await;
    assert_eq!(read["compliance"], job["compliance"]);
    assert_eq!(
        findings(&read)[0],
        finding("/title", "generic.age.digital_native", "warn")
    );
}

/// AC 6 through the API: the job's pack follows `location_country_code`, and its language
/// selects the phrases.
#[tokio::test]
async fn the_findings_follow_the_job_country_and_language() {
    let org = Org::new().await;
    let br = org
        .create(json!({
            "title": "Analyst",
            "language": "en-US",
            "location_country_code": "BR",
            "description": "We require GOOD appearance.",
        }))
        .await;
    assert_eq!(
        findings(&br),
        [
            finding("/description", "br.appearance.good_appearance", "block"),
            finding("/salary_min_cents", "br.pay.range_recommended", "warn"),
        ]
    );
    assert_eq!(br["compliance"]["findings"][0]["start"], 11);
    assert_eq!(
        br["compliance"]["findings"][0]["excerpt"],
        "GOOD appearance"
    );

    // The same English text in a pt-BR job: only the pt-BR phrases apply.
    let pt_br = org.patch(&br, json!({ "language": "pt-BR" })).await;
    assert_eq!(
        findings(&pt_br),
        [finding(
            "/salary_min_cents",
            "br.pay.range_recommended",
            "warn"
        )]
    );

    let eu = org
        .patch(
            &br,
            json!({ "location_country_code": "DE", "location_subdivision_code": null }),
        )
        .await;
    assert_eq!(
        findings(&eu),
        [finding(
            "/salary_min_cents",
            "eu.pay.range_required",
            "block"
        )]
    );

    let remote_us = org
        .patch(
            &br,
            json!({ "location_country_code": "US", "workplace_type": "remote" }),
        )
        .await;
    assert_eq!(
        findings(&remote_us),
        [finding(
            "/salary_min_cents",
            "us.pay.range_required",
            "block"
        )]
    );

    let generic = org
        .patch(&br, json!({ "location_country_code": "JP" }))
        .await;
    assert_eq!(generic["compliance"]["findings"], json!([]));
    assert_eq!(generic["compliance"]["blocking"], false);
}

/// Spec §6.3: the city is public text, so a phrase in it is a finding at `/location_city`, and a
/// phrase hidden with an invisible character is found too.
#[tokio::test]
async fn the_city_is_checked_like_any_public_text() {
    let org = Org::new().await;
    let job = org
        .create(json!({
            "title": "Engineer",
            "location_subdivision_code": "US-TX",
            "location_city": "Denver - men only",
        }))
        .await;
    assert_eq!(
        findings(&job),
        [finding("/location_city", "generic.sex.preference", "block")]
    );
    assert_eq!(job["compliance"]["blocking"], true);
    let city = &job["compliance"]["findings"][0];
    assert_eq!((&city["start"], &city["end"]), (&json!(9), &json!(17)));
    assert_eq!(city["excerpt"], "men only");

    // A soft hyphen inside a word hides nothing, and the offsets cover it.
    let hidden = org
        .patch(&job, json!({ "location_city": "Denver - m\u{AD}en only" }))
        .await;
    let city = &hidden["compliance"]["findings"][0];
    assert_eq!(city["pointer"], "/location_city");
    assert_eq!((&city["start"], &city["end"]), (&json!(9), &json!(18)));
    assert_eq!(city["excerpt"], "m\u{AD}en only");

    let cleared = org.patch(&job, json!({ "location_city": "Denver" })).await;
    assert_eq!(cleared["compliance"]["findings"], json!([]));
}

/// AC 3: the job profile states the pay transparency rule of each pack and the rule set version.
#[tokio::test]
async fn the_job_profile_states_pay_transparency_and_the_rules_version() {
    let app = AuthApp::new().await;
    let profile = |country: &'static str| {
        let router = app.router.clone();
        async move {
            let response =
                common::get(&router, &format!("/v1/countries/{country}/job-profile")).await;
            assert_eq!(response.status, 200, "{}", response.text);
            response.json()
        }
    };
    let us = profile("US").await;
    let pay = &us["pay_transparency"];
    assert_eq!(pay["range_required"], "by_subdivision");
    assert_eq!(pay["remote_requires_range"], true);
    let states: Vec<&str> = pay["subdivisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    for state in ["US-CA", "US-CO", "US-NY", "US-WA"] {
        assert!(states.contains(&state), "{state}");
    }
    assert!(!states.contains(&"US-TX"));
    assert!(states.windows(2).all(|pair| pair[0] < pair[1]));
    for (country, required) in [("DE", "always"), ("BR", "never"), ("JP", "never")] {
        let body = profile(country).await;
        assert_eq!(
            body["pay_transparency"],
            json!({
                "range_required": required,
                "subdivisions": [],
                "remote_requires_range": false,
            }),
            "{country}"
        );
        assert_eq!(body["rules_version"], us["rules_version"], "{country}");
    }
}

/// S2b AC 5: a job whose knockout question is "Are you pregnant?" is blocking, with the finding
/// at the question, on `GET .../jobs/{job_id}`, with `yes` and with `no` disqualifying.
#[tokio::test]
async fn a_knockout_question_about_pregnancy_blocks_with_either_answer() {
    let org = Org::new().await;
    let mut reports = Vec::new();
    for answer in ["yes", "no"] {
        let job = org
            .create(json!({
                "title": "Nurse",
                "location_subdivision_code": "US-TX",
                "knockout_questions": [
                    { "question": "Are you pregnant?", "disqualifying_answer": answer }
                ],
            }))
            .await;
        let read = org.call(&org.owner, "GET", &org.job_uri(&job), None).await;
        let compliance = &read["compliance"];
        assert_eq!(compliance["blocking"], true, "{answer}");
        assert_eq!(
            compliance["findings"],
            json!([{
                "rule_id": "generic.knockout.pregnancy",
                "severity": "block",
                "category": "pregnancy_or_family",
                "code": "compliance.generic.knockout.pregnancy",
                "legal_reference": "ILO Convention No. 183 (2000), art. 9",
                "pointer": "/knockout_questions/0/question",
                "start": 0,
                "end": 16,
                "excerpt": "Are you pregnant",
            }]),
            "{answer}"
        );
        reports.push(compliance.clone());
    }
    assert_eq!(reports[0], reports[1]);

    // The same words in the description are not a question to a candidate.
    let job = org
        .create(json!({
            "title": "Nurse",
            "location_subdivision_code": "US-TX",
            "description": "Are you pregnant? Our clinic can help.",
        }))
        .await;
    let read = org.call(&org.owner, "GET", &org.job_uri(&job), None).await;
    assert_eq!(read["compliance"]["blocking"], false);
    assert_eq!(read["compliance"]["findings"], json!([]));
}
