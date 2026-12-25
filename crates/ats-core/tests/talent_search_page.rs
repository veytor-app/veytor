//! A page of a structured search: its guard, its AI audit rows, its cursor, and what a refused
//! search leaves behind (spec §7.2; ADR 0012 section 3).

mod talent_world;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::country_packs::CountryCode;
use ats_core::cursor::Sealer;
use ats_core::geo::FixturePostalGeocoder;
use ats_core::ids::CandidateId;
use ats_core::privacy::audit::Actor;
use ats_core::talent::page::{
    LocationFilter, Page, PageRequest, SearchError, SearchFilter, SemanticUse, TalentSearch,
};
use ats_core::talent::query_embedding::QueryEmbeddings;
use ats_core::talent::settings::SearchSettings;
use serde_json::Value;
use sqlx::Row;
use talent_world::{Profile, World, now, world};
use uuid::Uuid;

const PARSED: &str = r#"{"version":1,
    "positions":[{"title":"Developer","start":"2019-01","end":"2021-12"},
                 {"title":"Lead","start":"2022-01"}],
    "skills":[{"name":"Rust","windows":[{"start":"2022-01"}]}],
    "languages":[]}"#;

fn search(w: &World) -> TalentSearch {
    TalentSearch {
        pool: w.pool.clone(),
        embeddings: QueryEmbeddings {
            pool: w.pool.clone(),
            ai: None,
            lock_timeout: Duration::from_secs(5),
        },
        geocoder: Arc::new(FixturePostalGeocoder),
        settings: SearchSettings {
            sealer: Sealer::new(&[7; 32], None),
            ..SearchSettings::ephemeral()
        },
        clock: Arc::new(ManualClock::new(now())),
        lock_timeout: Duration::from_secs(5),
    }
}

fn request<'a>(
    w: &World,
    text: &'a str,
    filter: &'a SearchFilter,
    cursor: Option<&'a str>,
    limit: u32,
) -> PageRequest<'a> {
    PageRequest {
        organization_id: w.org,
        business_unit_id: w.unit,
        country: CountryCode::parse("BR").expect("a country"),
        actor: Actor::User(w.owner),
        semantic_text: text,
        filter,
        cursor,
        limit,
        request_id: Uuid::new_v4().to_string(),
        trace_id: None,
    }
}

async fn page(w: &World, text: &str, cursor: Option<&str>, limit: u32) -> Page {
    let filter = SearchFilter::default();
    search(w)
        .search(request(w, text, &filter, cursor, limit))
        .await
        .expect("a page")
}

fn shown(page: &Page) -> Vec<CandidateId> {
    page.hits.iter().map(|hit| hit.candidate_id).collect()
}

/// The AI audit rows and the `talent_pool.searched` rows.
async fn written(w: &World) -> (i64, i64) {
    let mut tx = w.raw().await;
    let row = sqlx::query(
        "SELECT (SELECT count(*) FROM ai_scoring_audit_logs) AS ai,
                (SELECT count(*) FROM audit_logs WHERE action = 'talent_pool.searched') AS log",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("counts");
    (row.get("ai"), row.get("log"))
}

async fn engineers(w: &World, count: usize) {
    for months in 0..count {
        w.profile(Profile {
            words: "rust engineer",
            months: 12 + i32::try_from(months).expect("small"),
            parsed: PARSED,
            skill_keys: &["rust"],
            ..Profile::default()
        })
        .await;
    }
}

#[tokio::test]
async fn a_page_records_one_entry_per_candidate_and_no_text_of_the_search() {
    let w = world().await;
    engineers(&w, 3).await;
    let filter = SearchFilter {
        skills: vec!["RUST".to_owned()],
        ..SearchFilter::default()
    };

    let found = search(&w)
        .search(request(&w, "engineer canaryword", &filter, None, 2))
        .await
        .expect("a page");

    assert_eq!((found.total, found.hits.len()), (3, 2));
    assert_eq!(found.semantic, SemanticUse::Unavailable);
    assert!(found.next_cursor.is_some());
    let hit = &found.hits[0];
    assert_eq!(hit.rank, 1);
    let position = hit.latest_position.as_ref().expect("a position");
    assert_eq!(position.title, "Lead");
    let matched = &hit.justification.matched_skills[0];
    assert_eq!(
        (matched.chip.as_str(), matched.skill.as_str()),
        ("RUST", "Rust")
    );

    assert_eq!(written(&w).await, (2, 1));
    let mut tx = w.raw().await;
    let rows = sqlx::query(
        "SELECT a.feature, a.weights, a.usage_record_id, a.request_id, p.outcome
         FROM ai_scoring_audit_logs a
         JOIN ai_audit_payloads p ON p.entry_id = a.id",
    )
    .fetch_all(&mut *tx)
    .await
    .expect("entries");
    let mut input_digests: Vec<String> =
        sqlx::query_scalar("SELECT input_digest::text FROM ai_scoring_audit_logs")
            .fetch_all(&mut *tx)
            .await
            .expect("digests");
    input_digests.dedup();
    assert_eq!(input_digests.len(), 2, "two entries share no input digest");
    let mut request_ids = Vec::new();
    for row in &rows {
        assert_eq!(row.get::<String, _>("feature"), "talent.search");
        assert_eq!(row.get::<Option<Uuid>, _>("usage_record_id"), None);
        assert_eq!(
            row.get::<String, _>("weights"),
            rows[0].get::<String, _>("weights")
        );
        request_ids.push(row.get::<String, _>("request_id"));
        let outcome: String = row.get("outcome");
        assert!(
            !outcome.contains("RUST") && !outcome.contains("canaryword"),
            "{outcome}"
        );
    }
    request_ids.dedup();
    assert_eq!(request_ids.len(), 2);
    let details: Value =
        sqlx::query_scalar("SELECT details FROM audit_logs WHERE action = 'talent_pool.searched'")
            .fetch_one(&mut *tx)
            .await
            .expect("details");
    assert_eq!(details["total"], 3);
    assert_eq!(details["candidate_ids"].as_array().map(Vec::len), Some(2));
    assert!(!details.to_string().contains("canaryword"));
    for id in &request_ids {
        assert!(
            !details.to_string().contains(id),
            "the row names no entry's request"
        );
    }
}

#[tokio::test]
async fn the_cursor_continues_its_own_search_and_opens_for_no_other() {
    let w = world().await;
    engineers(&w, 3).await;

    let first = page(&w, "engineer", None, 2).await;
    let cursor = first.next_cursor.as_deref().expect("a next page");
    let second = page(&w, "engineer", Some(cursor), 2).await;

    assert_eq!(second.hits.len(), 1);
    assert_eq!(second.hits[0].rank, 3);
    assert!(!shown(&first).contains(&second.hits[0].candidate_id));
    assert_eq!(second.next_cursor, None);

    let filter = SearchFilter::default();
    let other = search(&w)
        .search(request(&w, "rust", &filter, Some(cursor), 2))
        .await;
    assert!(matches!(other, Err(SearchError::Cursor)));
}

#[tokio::test]
async fn a_refused_search_writes_nothing() {
    let w = world().await;
    engineers(&w, 1).await;
    let empty = SearchFilter::default();
    let unknown = SearchFilter {
        location: Some(LocationFilter {
            country_code: "BR".to_owned(),
            postal_code: Some("00000-000".to_owned()),
            radius_km: Some(10.0),
        }),
        ..SearchFilter::default()
    };

    let run = |text: &'static str, filter: &'static str| {
        let (empty, unknown) = (&empty, &unknown);
        let w = &w;
        async move {
            let filter = if filter == "unknown" { unknown } else { empty };
            search(w)
                .search(request(w, text, filter, None, 25))
                .await
                .err()
                .expect("a refusal")
        }
    };

    assert!(matches!(
        run("java ana@example.test", "").await,
        SearchError::IdentityKey(_)
    ));
    assert!(matches!(
        run("developer, male only", "").await,
        SearchError::Blocked(_)
    ));
    assert!(matches!(run("  ", "").await, SearchError::EmptyQuery));
    assert!(matches!(
        run("", "unknown").await,
        SearchError::PostalCodeUnknown
    ));
    assert_eq!(written(&w).await, (0, 0));
}

#[tokio::test]
async fn over_the_organization_budget_nothing_is_written() {
    let w = world().await;
    engineers(&w, 1).await;
    let mut service = search(&w);
    service.settings.audit_entries_per_minute = 200;
    let filter = SearchFilter::default();

    service
        .search(request(&w, "engineer", &filter, None, 50))
        .await
        .expect("within the budget");
    let refused = service
        .search(request(&w, "engineer", &filter, None, 50))
        .await;

    assert!(
        matches!(refused, Err(SearchError::RateLimited(wait)) if wait == Duration::from_secs(10))
    );
    assert_eq!(written(&w).await, (1, 1));
}

#[tokio::test]
async fn the_sixty_first_search_of_a_minute_is_refused() {
    let w = world().await;
    let service = search(&w);
    let filter = SearchFilter::default();
    for _ in 0..60 {
        service
            .search(request(&w, "engineer", &filter, None, 1))
            .await
            .expect("within the limit");
    }

    let refused = service
        .search(request(&w, "engineer", &filter, None, 1))
        .await;

    assert!(matches!(refused, Err(SearchError::RateLimited(_))));
}

#[tokio::test]
async fn a_consent_withdrawn_while_the_page_is_guarded_leaves_no_trace_of_the_candidate() {
    let w = world().await;
    engineers(&w, 2).await;
    let before = page(&w, "engineer", None, 25).await;
    let leaving = before.hits[0].candidate_id;

    // Holds the candidate's row, so the guard waits after the statement has selected them.
    let mut writer = w.raw().await;
    sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR NO KEY UPDATE")
        .bind(leaving.as_uuid())
        .execute(&mut *writer)
        .await
        .expect("a lock");
    let release = async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock')",
            )
            .fetch_one(&w.pool)
            .await
            .expect("activity");
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
        sqlx::query(
            "INSERT INTO privacy_consents
             SELECT (jsonb_populate_record(g, jsonb_build_object('id', gen_random_uuid(),
                 'action', 'withdrawn', 'expires_at', NULL,
                 'occurred_at', g.occurred_at + interval '1 second'))).*
             FROM privacy_consents g WHERE g.candidate_id = $1 AND g.purpose = 'ai_scoring'",
        )
        .bind(leaving.as_uuid())
        .execute(&mut *writer)
        .await
        .expect("a withdrawal");
        writer.commit().await.expect("release");
    };

    let (found, ()) = tokio::join!(page(&w, "engineer", None, 25), release);

    assert_eq!(found.total, 1);
    assert!(!shown(&found).contains(&leaving));
    assert_eq!(found.hits[0].rank, 1);
    assert_eq!(written(&w).await, (3, 2));
}

#[tokio::test]
async fn a_statement_over_its_time_is_cancelled_and_writes_nothing() {
    let w = world().await;
    engineers(&w, 1).await;
    let mut blocker = w.raw().await;
    sqlx::query("LOCK TABLE talent_profiles IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .expect("lock");
    let mut service = search(&w);
    service.lock_timeout = Duration::from_secs(60);
    service.settings.statement_timeout = Duration::from_millis(200);

    let refused = service
        .search(request(&w, "engineer", &SearchFilter::default(), None, 2))
        .await;
    blocker.rollback().await.expect("rollback");

    assert!(matches!(refused, Err(SearchError::Database(_))));
    assert_eq!(written(&w).await, (0, 0));
}
