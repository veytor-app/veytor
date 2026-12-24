//! Board search and filters (spec `pipeline-and-scorecards` §7.11, ATS-004 S7) over HTTP.

mod common;

use ats_core::auth::OrgRole;
use ats_core::ids::{CandidateId, JobId, OrganizationId};
use ats_core::jobs::{JobStatus, testing as jobs_testing};
use ats_core::testing;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, TestResponse, call};

struct Board {
    app: AuthApp,
    org: OrganizationId,
    scope: String,
    job: String,
    session: String,
}

impl Board {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let (org, unit) = testing::create_organization(&app.pool, "pipeline-search").await;
        let owner =
            testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let session = common::session_for(&app.pool, org, owner).await;
        let scope = format!("/v1/business-units/{unit}");
        let job = call(
            &app.router,
            "POST",
            &format!("{scope}/jobs"),
            &session,
            Some(json!({"title": "Engineer"})),
        )
        .await;
        assert_eq!(job.status, 201, "{}", job.text);
        let job = job.json()["id"].as_str().unwrap().to_owned();
        jobs_testing::set_job_status(
            &app.pool,
            JobId::from_uuid(Uuid::parse_str(&job).unwrap()),
            JobStatus::Open,
            common::start_time(),
        )
        .await;
        Self {
            app,
            org,
            scope,
            job,
            session,
        }
    }

    async fn get(&self, suffix: &str) -> TestResponse {
        call(
            &self.app.router,
            "GET",
            &format!("{}{suffix}", self.scope),
            &self.session,
            None,
        )
        .await
    }

    /// Adds a candidate and their application to the job. Returns the application.
    async fn add(&self, name: &str, email: &str) -> Value {
        let candidate = call(
            &self.app.router,
            "POST",
            &format!("{}/candidates", self.scope),
            &self.session,
            Some(json!({"full_name": name, "email": email})),
        )
        .await;
        assert_eq!(candidate.status, 201, "{}", candidate.text);
        let application = call(
            &self.app.router,
            "POST",
            &format!("{}/jobs/{}/applications", self.scope, self.job),
            &self.session,
            Some(json!({"candidate_id": candidate.json()["id"]})),
        )
        .await;
        assert_eq!(application.status, 201, "{}", application.text);
        application.json()
    }

    async fn board(&self, query: &str) -> TestResponse {
        self.get(&format!("/jobs/{}/pipeline?{query}", self.job))
            .await
    }

    async fn column(&self, stage: &str, query: &str) -> TestResponse {
        self.get(&format!(
            "/jobs/{}/applications?stage_id={stage}&{query}",
            self.job
        ))
        .await
    }

    /// Sets columns of one application.
    async fn update_application(&self, application: &Value, set: &str) {
        let mut tx = testing::tenant_tx(&self.app.pool, self.org).await;
        let sql = format!("UPDATE applications SET {set} WHERE organization_id = $1 AND id = $2");
        let id = Uuid::parse_str(application["id"].as_str().unwrap()).unwrap();
        let updated = testing::try_execute(&mut tx, &sql, self.org.as_uuid(), id)
            .await
            .unwrap();
        assert_eq!(updated, 1);
        tx.commit().await.unwrap();
    }
}

fn board_names(response: &TestResponse) -> Vec<String> {
    assert_eq!(response.status, 200, "{}", response.text);
    let mut names: Vec<String> = response.json()["stages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|stage| stage["items"].as_array().unwrap().clone())
        .map(|card| card["candidate"]["full_name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

fn column_names(response: &TestResponse) -> Vec<String> {
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card["candidate"]["full_name"].as_str().unwrap().to_owned())
        .collect()
}

fn encode(term: &str) -> String {
    term.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

fn assert_code(response: &TestResponse, pointer: &str, code: &str) {
    assert_eq!(response.status, 422, "{}", response.text);
    let error = &response.json()["errors"][0];
    assert_eq!(error["pointer"], pointer, "{}", response.text);
    assert_eq!(error["code"], code, "{}", response.text);
}

#[tokio::test]
async fn search_matches_names_and_emails_without_case_or_accents() {
    let board = Board::new().await;
    let first = board.add("José Álvarez", "alvarez@corp.example").await;
    board
        .add("Jose\u{301} Decomposed", "decomposed@corp.example")
        .await;
    board.add("Maria Silva", "maria@silva-mail.example").await;
    let stage = first["stage_id"].as_str().unwrap().to_owned();
    let both = vec![
        "José Álvarez".to_owned(),
        "Jose\u{301} Decomposed".to_owned(),
    ];
    let mut both_sorted = both.clone();
    both_sorted.sort();

    for term in [
        "José",
        "JOSÉ",
        "jose",
        "JOSE",
        "Jose\u{301}",
        "OSÉ",
        "álvarez",
        "ALVAREZ",
    ] {
        let wanted = if term.to_lowercase().contains("alvarez") || term.contains("lvarez") {
            vec!["José Álvarez".to_owned()]
        } else {
            both_sorted.clone()
        };
        let encoded = encode(term);
        assert_eq!(
            board_names(&board.board(&format!("q={encoded}")).await),
            wanted,
            "board q={term}"
        );
        let mut column = column_names(&board.column(&stage, &format!("q={encoded}")).await);
        column.sort();
        assert_eq!(column, wanted, "column q={term}");
    }

    // Part of an email, and the email's own case.
    for term in ["silva-mail", "ria@silva", "MARIA@SILVA"] {
        assert_eq!(
            board_names(&board.board(&format!("q={}", encode(term))).await),
            ["Maria Silva"],
            "q={term}"
        );
    }
    assert!(
        board_names(&board.board("q=nobody").await).is_empty(),
        "a term that matches nothing returns nothing"
    );
}

#[tokio::test]
async fn percent_and_underscore_match_literally() {
    let board = Board::new().await;
    board.add("50% Match", "fifty-percent@corp.example").await;
    board.add("50 Match", "fifty@corp.example").await;
    board.add("john_x Smith", "underscore@corp.example").await;
    board
        .add("johnnx Smith", "no-underscore@corp.example")
        .await;

    assert_eq!(
        board_names(&board.board(&format!("q={}", encode("0% mat"))).await),
        ["50% Match"]
    );
    assert_eq!(
        board_names(&board.board(&format!("q={}", encode("john_x"))).await),
        ["john_x Smith"]
    );
    assert_eq!(
        board_names(&board.board(&format!("q={}", encode("0 mat"))).await),
        ["50 Match"]
    );
}

#[tokio::test]
async fn terms_without_three_letters_or_digits_are_refused_on_both_reads() {
    let board = Board::new().await;
    let stage = board.add("Maria Silva", "maria@silva.example").await["stage_id"]
        .as_str()
        .unwrap()
        .to_owned();
    for term in ["", "ab", "@@@", "-.-", "e\u{301}e\u{301}", "a b", "%%%"] {
        let encoded = encode(term);
        assert_code(
            &board.board(&format!("q={encoded}")).await,
            "/q",
            "search.too_short",
        );
        assert_code(
            &board.column(&stage, &format!("q={encoded}")).await,
            "/q",
            "search.too_short",
        );
    }
    // Three letters pass, and so do three digits and a run inside punctuation.
    for term in ["mar", "123", "-mar-"] {
        let response = board.board(&format!("q={}", encode(term))).await;
        assert_eq!(response.status, 200, "{term}: {}", response.text);
    }
}

#[tokio::test]
async fn bad_values_and_bounds_get_422() {
    let board = Board::new().await;
    let stage = board.add("Maria Silva", "maria@silva.example").await["stage_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let long = "a".repeat(101);
    for (query, pointer) in [
        (format!("q={long}"), "/q"),
        ("q=abc%00def".to_owned(), "/q"),
        (
            "entered_after=-005000-01-01T00:00:00Z".to_owned(),
            "/entered_after",
        ),
        (
            "entered_before=-005000-01-01T00:00:00Z".to_owned(),
            "/entered_before",
        ),
        ("entered_after=yesterday".to_owned(), "/entered_after"),
        (
            "entered_before=2026-13-01T00:00:00Z".to_owned(),
            "/entered_before",
        ),
        ("entered_after=2026-01-01".to_owned(), "/entered_after"),
        (
            "entered_after=2026-02-01T00:00:00Z&entered_before=2026-01-01T00:00:00Z".to_owned(),
            "/entered_after",
        ),
        ("scorecards=bogus".to_owned(), "/scorecards"),
        ("scorecards=".to_owned(), "/scorecards"),
    ] {
        for response in [
            board.board(&query).await,
            board.column(&stage, &query).await,
        ] {
            assert_eq!(response.status, 422, "{query}: {}", response.text);
            assert_eq!(response.json()["errors"][0]["pointer"], pointer, "{query}");
        }
    }
    // A hundred characters are allowed, and equal bounds are an empty range, not an error.
    let hundred = "a".repeat(100);
    assert_eq!(board.board(&format!("q={hundred}")).await.status, 200);
    let same = "2026-01-01T00:00:00Z";
    let response = board
        .board(&format!("entered_after={same}&entered_before={same}"))
        .await;
    assert_eq!(board_names(&response), Vec::<String>::new());
}

#[tokio::test]
async fn filters_follow_time_in_stage_and_scorecard_status_and_combine() {
    let board = Board::new().await;
    let people = [
        ("Ana One", "one@x.example", "2026-03-01T00:00:00Z", (0, 0)),
        ("Bea Two", "two@x.example", "2026-03-02T00:00:00Z", (1, 0)),
        (
            "Cy Three",
            "three@x.example",
            "2026-03-03T00:00:00Z",
            (0, 2),
        ),
        ("Di Four", "four@x.example", "2026-03-04T00:00:00Z", (2, 1)),
        ("Ed Five", "five@x.example", "2026-03-05T00:00:00Z", (0, 0)),
    ];
    let mut stage = String::new();
    for (name, email, entered, (requested, submitted)) in people {
        let application = board.add(name, email).await;
        stage = application["stage_id"].as_str().unwrap().to_owned();
        board
            .update_application(
                &application,
                &format!(
                    "stage_entered_at = TIMESTAMPTZ '{entered}',
                     scorecards_requested = {requested}, scorecards_submitted = {submitted}"
                ),
            )
            .await;
    }

    let cases = [
        ("scorecards=pending", vec!["Bea Two", "Di Four"]),
        ("scorecards=complete", vec!["Cy Three"]),
        ("scorecards=none", vec!["Ana One", "Ed Five"]),
        (
            "entered_after=2026-03-02T00:00:00Z",
            vec!["Bea Two", "Cy Three", "Di Four", "Ed Five"],
        ),
        (
            "entered_before=2026-03-04T00:00:00Z",
            vec!["Ana One", "Bea Two", "Cy Three"],
        ),
        (
            "entered_after=2026-03-02T00:00:00Z&entered_before=2026-03-05T00:00:00Z&scorecards=pending",
            vec!["Bea Two", "Di Four"],
        ),
        (
            "entered_after=2026-03-02T05:00:00%2B05:00&scorecards=complete&q=three",
            vec!["Cy Three"],
        ),
        ("q=five&scorecards=pending", vec![]),
    ];
    for (query, expected) in cases {
        let mut expected: Vec<String> = expected.into_iter().map(str::to_owned).collect();
        expected.sort();
        assert_eq!(board_names(&board.board(query).await), expected, "{query}");
        let mut column = column_names(&board.column(&stage, query).await);
        column.sort();
        assert_eq!(column, expected, "column {query}");
        let matched = board.board(query).await.json()["stages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|column| column["matched_count"].as_u64().unwrap())
            .sum::<u64>();
        assert_eq!(matched, expected.len() as u64, "matched_count {query}");
    }
}

#[tokio::test]
async fn a_scorecard_status_counts_every_stage_not_the_current_one() {
    let board = Board::new().await;
    let application = board.add("Ana One", "one@x.example").await;
    let id = application["id"].as_str().unwrap().to_owned();
    // A pending scorecard that belongs to an earlier stage still makes the card pending.
    board
        .update_application(&application, "scorecards_requested = 1")
        .await;
    let stages = board
        .get(&format!("/jobs/{}/stages", board.job))
        .await
        .json();
    let target = stages["items"][3]["id"].as_str().unwrap().to_owned();
    let current = application["stage_id"].as_str().unwrap().to_owned();
    assert_ne!(current, target);
    let response = call(
        &board.app.router,
        "POST",
        &format!("{}/applications/{id}/move-stage", board.scope),
        &board.session,
        Some(json!({"to_stage_id": target, "from_stage_id": current, "expected_revision": 0})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        board_names(&board.board("scorecards=pending").await),
        ["Ana One"]
    );
    assert!(board_names(&board.board("scorecards=complete").await).is_empty());
    assert!(board_names(&board.board("scorecards=none").await).is_empty());
}

#[tokio::test]
async fn matched_count_appears_next_to_application_count_only_with_a_parameter() {
    let board = Board::new().await;
    board.add("Maria Silva", "maria@silva.example").await;
    board.add("Maria Souza", "souza@silva.example").await;
    board.add("Jose Alves", "jose@alves.example").await;

    let plain = board.board("").await.json();
    for stage in plain["stages"].as_array().unwrap() {
        assert!(stage.get("matched_count").is_none(), "{stage}");
        assert!(stage["application_count"].is_u64());
    }
    for query in [
        "q=maria",
        "scorecards=none",
        "entered_after=2000-01-01T00:00:00Z",
        "q=zzzz",
    ] {
        let filtered = board.board(query).await.json();
        let stages = filtered["stages"].as_array().unwrap();
        assert_eq!(stages.len(), plain["stages"].as_array().unwrap().len());
        for stage in stages {
            assert!(stage["matched_count"].is_u64(), "{query}: {stage}");
            assert!(stage["application_count"].is_u64(), "{query}: {stage}");
        }
        let applied = &stages[0];
        assert_eq!(applied["application_count"], 3, "{query}");
    }
    let maria = board.board("q=maria").await.json();
    assert_eq!(maria["stages"][0]["matched_count"], 2);
    let none = board.board("q=zzzz").await.json();
    assert_eq!(none["stages"][0]["matched_count"], 0);
}

#[tokio::test]
async fn search_never_returns_other_organizations_units_or_erased_values() {
    let board = Board::new().await;
    board.add("Maria Silva", "maria@silva.example").await;
    let erased = board.add("Zelda Erasable", "zelda@erasable.example").await;

    // A name that exists only in another organization, and one only in another unit.
    let (other_org, other_unit) = testing::create_organization(&board.app.pool, "other").await;
    let other_user = testing::insert_user(
        &board.app.pool,
        other_org,
        "other@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    testing::insert_candidate(
        &board.app.pool,
        other_org,
        other_unit,
        other_user,
        "Zebulon Elsewhere",
        "zebulon@elsewhere.example",
        common::start_time(),
    )
    .await;
    let second_unit = testing::create_business_unit(&board.app.pool, board.org, "Second").await;
    let owner = testing::insert_user(
        &board.app.pool,
        board.org,
        "second@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    testing::insert_candidate(
        &board.app.pool,
        board.org,
        second_unit,
        owner,
        "Zeno Otherunit",
        "zeno@otherunit.example",
        common::start_time(),
    )
    .await;
    for term in ["zebulon", "elsewhere", "zeno", "otherunit"] {
        assert!(board_names(&board.board(&format!("q={term}")).await).is_empty());
        assert_eq!(
            board.board(&format!("q={term}")).await.json()["stages"][0]["matched_count"],
            0
        );
    }

    // An erased candidate's name and email never match, and the card shows no value.
    let candidate = CandidateId::from_uuid(
        Uuid::parse_str(erased["candidate"]["id"].as_str().unwrap()).unwrap(),
    );
    assert_eq!(
        board_names(&board.board("q=zelda").await),
        ["Zelda Erasable"]
    );
    testing::anonymize_candidate(&board.app.pool, candidate, common::start_time()).await;
    for term in ["zelda", "erasable", "zelda@erasable"] {
        let response = board.board(&format!("q={}", encode(term))).await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert!(!response.text.contains("Zelda"), "{}", response.text);
        assert_eq!(response.json()["stages"][0]["matched_count"], 0, "{term}");
    }
}
