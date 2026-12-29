//! A page of a structured search: its guard, its AI audit rows, its cursor, and what a refused
//! search leaves behind (spec §7.2; ADR 0012 section 3).

mod talent_world;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway,
    ManualClock,
};
use ats_core::country_packs::{CountryCode, DistanceUnit, Purpose};
use ats_core::cursor::Sealer;
use ats_core::geo::FixturePostalGeocoder;
use ats_core::ids::{ApiKeyId, CandidateId, UserId};
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::{require_active_consent, require_active_consents_many};
use ats_core::talent::jobs::TalentAi;
use ats_core::talent::page::{
    LocationFilter, Page, PageRequest, SearchError, SearchFilter, SemanticUse, TalentSearch,
};
use ats_core::talent::query::screen;
use ats_core::talent::query_embedding::QueryEmbeddings;
use ats_core::talent::settings::SearchSettings;
use ats_core::talent::skill_keys_of;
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
        distance_unit: DistanceUnit::Km,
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
async fn the_cursor_is_the_users_however_they_came() {
    let w = world().await;
    engineers(&w, 3).await;
    let other_unit = ats_core::testing::create_business_unit(&w.pool, w.org, "other").await;
    let first = page(&w, "engineer", None, 2).await;
    let cursor = first.next_cursor.as_deref().expect("a next page");
    let filter = SearchFilter::default();
    let next = |actor, unit| {
        let mut request = request(&w, "engineer", &filter, Some(cursor), 2);
        request.actor = actor;
        request.business_unit_id = unit;
        let search = search(&w);
        async move { search.search(request).await }
    };

    for api_key_id in [
        Some(ApiKeyId::from_uuid(Uuid::new_v4())),
        Some(ApiKeyId::from_uuid(Uuid::new_v4())),
        None,
    ] {
        let via_mcp = Actor::UserViaMcp {
            user: w.owner,
            api_key_id,
        };
        let second = next(via_mcp, w.unit).await.expect("the same user's page");
        assert_eq!(second.hits.len(), 1);
    }
    for (actor, unit) in [
        (Actor::User(UserId::from_uuid(Uuid::new_v4())), w.unit),
        (Actor::User(w.owner), other_unit),
        (
            Actor::ApiKey(ApiKeyId::from_uuid(w.owner.as_uuid())),
            w.unit,
        ),
    ] {
        assert!(matches!(next(actor, unit).await, Err(SearchError::Cursor)));
    }
}

/// A search whose embedding calls the returned provider counts.
fn search_with_provider(w: &World) -> (TalentSearch, Arc<FakeProvider>) {
    let env = EnvCredentialResolver::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("fake".to_owned()),
        "LLM_MODEL" => Some("fake-model".to_owned()),
        "LLM_EMBEDDING_MODEL" => Some("fake-embed".to_owned()),
        _ => None,
    })
    .expect("a fake provider");
    let credentials = Arc::new(
        DbCredentialResolver::new(w.pool.clone(), None)
            .with_fallback(CredentialsFallback::Env, env),
    );
    let fake = Arc::new(FakeProvider::new());
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        Arc::new(ManualClock::new(now())),
    )
    .with_provider(fake.clone())
    .with_authorization_pool(w.pool.clone());
    let mut search = search(w);
    search.embeddings.ai = Some(TalentAi {
        gateway,
        credentials,
    });
    (search, fake)
}

#[tokio::test]
async fn a_text_with_nothing_to_search_is_empty() {
    let w = world().await;
    engineers(&w, 1).await;
    let (search, fake) = search_with_provider(&w);
    let none = SearchFilter::default();
    let years = SearchFilter {
        min_years: Some(1),
        ..SearchFilter::default()
    };

    for (searches, text) in (1..).zip(["2019", "\u{200B}", "!!!"]) {
        let refused = search.search(request(&w, text, &none, None, 25)).await;
        assert!(matches!(refused, Err(SearchError::EmptyQuery)), "{text:?}");
        assert_eq!(written(&w).await, (searches - 1, searches - 1), "{text:?}");

        let found = search
            .search(request(&w, text, &years, None, 25))
            .await
            .expect("a filtered page");
        assert_eq!(found.semantic, SemanticUse::NotRequested, "{text:?}");
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].justification.text_rank, None);
        assert_eq!(written(&w).await, (searches, searches), "{text:?}");
    }
    assert!(fake.embed_requests().is_empty());

    search
        .search(request(&w, "C++", &none, None, 25))
        .await
        .expect("a page");
    assert_eq!(fake.embed_requests().len(), 1);
}

/// A profile weighted as the refresh builds it: its skills are `A`, its resume text is `D`.
async fn resume(w: &World, skills: &str, body: &str) -> CandidateId {
    let candidate = w.profile(Profile::default()).await;
    let mut tx = w.raw().await;
    sqlx::query(
        "UPDATE talent_profiles
         SET search_document = setweight(to_tsvector('english', $2), 'A')
             || setweight(to_tsvector('english', $3), 'D')
         WHERE candidate_id = $1",
    )
    .bind(candidate.as_uuid())
    .bind(skills)
    .bind(body)
    .execute(&mut *tx)
    .await
    .expect("a search document");
    tx.commit().await.expect("commit");
    candidate
}

/// ADR 0012 section 3: the weights and the length normalization of the text rank.
#[tokio::test]
async fn a_short_resume_with_the_skills_outranks_a_long_one_with_the_words_in_its_body() {
    let w = world().await;
    let filler = |words: usize| "delivered reliable services for customers ".repeat(words / 5);
    let short = resume(&w, "kubernetes terraform", "platform engineer").await;
    let long = resume(
        &w,
        "",
        &("operated kubernetes with terraform ".repeat(15) + &filler(600)),
    )
    .await;
    for (skills, body) in [
        ("java", filler(20)),
        ("", "kubernetes ".to_owned() + &filler(80)),
        ("", "terraform ".to_owned() + &filler(200)),
        ("python", filler(400)),
    ] {
        resume(&w, skills, &body).await;
    }

    let found = page(&w, "kubernetes terraform", None, 25).await;

    let ranked = shown(&found);
    assert_eq!(
        ranked.len(),
        4,
        "the resumes with neither word do not match"
    );
    assert_eq!(ranked[0], short);
    assert!(ranked.contains(&long));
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

/// The page of `search_text` with `leaving` withdrawing between its statement and its guard.
async fn page_while_withdrawing(w: &World, leaving: CandidateId, limit: u32) -> Page {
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

    let (found, ()) = tokio::join!(page(w, "engineer", None, limit), release);
    found
}

#[tokio::test]
async fn a_consent_withdrawn_while_the_page_is_guarded_leaves_no_trace_of_the_candidate() {
    let w = world().await;
    engineers(&w, 2).await;
    let before = page(&w, "engineer", None, 25).await;
    let leaving = before.hits[0].candidate_id;

    let found = page_while_withdrawing(&w, leaving, 25).await;

    assert_eq!(found.total, 1);
    assert!(!shown(&found).contains(&leaving));
    assert_eq!(found.hits[0].rank, 1);
    assert_eq!(written(&w).await, (3, 2));
}

#[tokio::test]
async fn a_withdrawal_of_the_lookahead_alone_leaves_no_next_page() {
    let w = world().await;
    engineers(&w, 3).await;
    let lookahead = page(&w, "engineer", None, 25).await.hits[2].candidate_id;

    let found = page_while_withdrawing(&w, lookahead, 2).await;

    assert_eq!((found.total, found.hits.len()), (2, 2));
    assert_eq!(found.next_cursor, None);
}

#[tokio::test]
async fn a_candidate_who_moves_behind_the_cursor_is_evaluated_and_recorded_again() {
    let w = world().await;
    engineers(&w, 3).await;
    let filter = SearchFilter {
        max_years: Some(50),
        ..SearchFilter::default()
    };
    let service = search(&w);
    let first = service
        .search(request(&w, "", &filter, None, 2))
        .await
        .expect("a page");
    let moved = first.hits[0].candidate_id;
    let mut tx = w.raw().await;
    sqlx::query("UPDATE talent_profiles SET experience_months = 1 WHERE candidate_id = $1")
        .bind(moved.as_uuid())
        .execute(&mut *tx)
        .await
        .expect("a refresh");
    tx.commit().await.expect("commit");

    let second = service
        .search(request(&w, "", &filter, first.next_cursor.as_deref(), 25))
        .await
        .expect("a page");

    assert_eq!(shown(&second).last(), Some(&moved));
    assert_eq!(second.hits.len(), 2);
    assert_eq!(written(&w).await, (4, 2));
    let mut tx = w.raw().await;
    let entries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_scoring_audit_logs WHERE candidate_id = $1")
            .bind(moved.as_uuid())
            .fetch_one(&mut *tx)
            .await
            .expect("a count");
    assert_eq!(entries, 2);
}

#[tokio::test]
async fn the_entry_states_a_distance_as_the_result_shows_it() {
    let w = world().await;
    w.profile(Profile {
        country: Some("US"),
        point: Some((37.80, -122.41)),
        ..Profile::default()
    })
    .await;
    let filter = SearchFilter {
        location: Some(LocationFilter {
            country_code: "US".to_owned(),
            postal_code: Some("94103".to_owned()),
            radius_km: Some(50.0),
        }),
        ..SearchFilter::default()
    };

    let found = search(&w)
        .search(PageRequest {
            distance_unit: DistanceUnit::Mi,
            ..request(&w, "", &filter, None, 25)
        })
        .await
        .expect("a page");

    let shown = found.hits[0]
        .justification
        .distance(DistanceUnit::Mi)
        .expect("a distance");
    let mut tx = w.raw().await;
    let outcome: String = sqlx::query_scalar("SELECT outcome FROM ai_audit_payloads")
        .fetch_one(&mut *tx)
        .await
        .expect("an entry");
    let outcome: Value = serde_json::from_str(&outcome).expect("JSON");
    let justification = &outcome["justification"];
    assert_eq!(
        justification["distance"],
        serde_json::json!({ "value": shown.value, "unit": "mi" })
    );
    assert_eq!((shown.value * 10.0).fract(), 0.0);
    assert!(justification.get("distance_km").is_none());
}

#[tokio::test]
async fn a_burst_of_searches_does_not_starve_another_audit_writer() {
    let w = world().await;
    engineers(&w, 5).await;
    let lock_timeout = Duration::from_secs(2);
    let mut service = search(&w);
    service.lock_timeout = lock_timeout;
    let mut burst = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let service = service.clone();
        let (org, unit, owner) = (w.org, w.unit, w.owner);
        burst.spawn(async move {
            let filter = SearchFilter::default();
            service
                .search(PageRequest {
                    organization_id: org,
                    business_unit_id: unit,
                    country: CountryCode::parse("BR").expect("a country"),
                    distance_unit: DistanceUnit::Km,
                    actor: Actor::User(owner),
                    semantic_text: "engineer",
                    filter: &filter,
                    cursor: None,
                    limit: 5,
                    request_id: Uuid::new_v4().to_string(),
                    trace_id: None,
                })
                .await
                .map(|page| page.hits.len())
        });
    }

    for _ in 0..10 {
        // An appender of its own: it waits for the chain head no longer than `lock_timeout`.
        let mut tx = w.raw().await;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(lock_timeout.as_millis().to_string())
            .execute(&mut *tx)
            .await
            .expect("lock_timeout");
        sqlx::query("SELECT 1 FROM ai_audit_chain_heads WHERE organization_id = $1 FOR UPDATE")
            .bind(w.org.as_uuid())
            .execute(&mut *tx)
            .await
            .expect("the chain head within lock_timeout");
        tx.commit().await.expect("commit");
    }

    for hits in burst.join_all().await {
        assert_eq!(hits.expect("a page"), 5);
    }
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

#[tokio::test]
async fn the_batch_guard_decides_as_the_single_one() {
    let w = world().await;
    let active = w.profile(Profile::default()).await;
    let withdrawn = w.profile(Profile::default()).await;
    w.consent(withdrawn, Purpose::AiScoring, ConsentAction::Withdrawn)
        .await;
    let anonymized = w.profile(Profile::default()).await;
    let mut tx = w.raw().await;
    sqlx::query(
        "UPDATE candidates SET anonymized_at = now(), full_name = NULL, email = NULL,
             phone = NULL, linkedin_url = NULL, tax_id_kind = NULL, tax_id_digest = NULL,
             privacy_notice_status = NULL
         WHERE id = $1",
    )
    .bind(anonymized.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("anonymized");
    tx.commit().await.expect("commit");
    let absent = CandidateId::from_uuid(Uuid::new_v4());
    let all = [active, withdrawn, anonymized, absent];
    let purposes = [Purpose::TalentPool, Purpose::AiScoring];

    // Now, and after the talent pool grants expired.
    for hours in [0, 25] {
        let at = now() + jiff::SignedDuration::from_hours(hours);
        let mut tx = ats_core::testing::tenant_tx(&w.pool, w.org).await;
        let many = require_active_consents_many(&mut tx, w.unit, &all, &purposes, at)
            .await
            .expect("the batch");
        for candidate in all {
            let mut single = Vec::new();
            for purpose in purposes {
                if let Ok(proof) =
                    require_active_consent(&mut tx, w.unit, candidate, purpose, at).await
                {
                    single.push(proof.consent_id());
                }
            }
            let batch = many.get(&candidate).map(|proofs| {
                proofs
                    .iter()
                    .map(|proof| proof.consent_id())
                    .collect::<Vec<_>>()
            });
            assert_eq!(batch, (single.len() == 2).then_some(single));
        }
    }
}

/// The two documents of a pair are equally long, so only a matched word could set them apart
/// (the rank divides by the length of the document).
#[tokio::test]
async fn a_stated_sex_adds_nothing_to_the_text_score() {
    let w = world().await;
    for (stated, unstated, query) in [
        ("java developer male", "java developer remote", "java male"),
        (
            "java developer sexo masculino",
            "java developer open source",
            "java male",
        ),
        (
            "java developer sexo masculino",
            "java developer open source",
            "java masculino",
        ),
    ] {
        let Ok(screened) = screen(query, &[], CountryCode::parse("BR").expect("a country")) else {
            panic!("refused: {query}");
        };
        let mut scores = Vec::new();
        for words in [stated, unstated] {
            let candidate = w
                .profile(Profile {
                    words,
                    ..Profile::default()
                })
                .await;
            let mut tx = w.raw().await;
            let score: f32 = sqlx::query_scalar(
                "SELECT ts_rank_cd('{0.1,0.2,0.4,1.0}'::real[], search_document,
                        talvoro_or_tsquery(text_config::regconfig, $1), 33)
                 FROM talent_profiles WHERE candidate_id = $2",
            )
            .bind(screened.text_query.as_deref())
            .bind(candidate.as_uuid())
            .fetch_one(&mut *tx)
            .await
            .expect("a score");
            scores.push(score);
        }
        assert_eq!(
            scores[0].to_bits(),
            scores[1].to_bits(),
            "{query}: {scores:?}"
        );
    }
}

#[tokio::test]
async fn a_skill_chip_of_five_words_finds_the_candidate_who_has_that_skill() {
    const SKILL: &str = "SQL e modelagem de dados";
    let w = world().await;
    engineers(&w, 1).await;
    let keys: Vec<&'static str> = skill_keys_of(SKILL)
        .into_iter()
        .map(|key| &*key.leak())
        .collect();
    let holder = w
        .profile(Profile {
            words: "data analyst SQL e modelagem de dados",
            parsed: PARSED,
            skill_keys: keys.leak(),
            ..Profile::default()
        })
        .await;

    let filter = SearchFilter {
        skills: vec![SKILL.to_owned()],
        ..SearchFilter::default()
    };
    let page = search(&w)
        .search(request(&w, "", &filter, None, 20))
        .await
        .expect("a page");

    assert_eq!(shown(&page), [holder]);
}
