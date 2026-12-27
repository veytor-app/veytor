//! What a search never does, whatever it is asked (spec §9 S1 items 3 and 7): send or keep a key
//! or a number of its text, build a page from a dropped row, page one
//! candidate twice, or cross an organization.

mod talent_world;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway,
    ManualClock,
};
use ats_core::auth::OrgRole;
use ats_core::candidates::identity::KeyKind;
use ats_core::country_packs::{CountryCode, Purpose};
use ats_core::cursor::Sealer;
use ats_core::db;
use ats_core::geo::FixturePostalGeocoder;
use ats_core::ids::{BusinessUnitId, CandidateId, UserId};
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::talent::jobs::TalentAi;
use ats_core::talent::lookup::{LookupRequest, TalentLookup};
use ats_core::talent::page::{Page, PageRequest, SearchError, SearchFilter, TalentSearch};
use ats_core::talent::query_embedding::QueryEmbeddings;
use ats_core::talent::settings::SearchSettings;
use ats_core::testing::{self, TestDatabase};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sha2::{Digest as _, Sha256};
use sqlx::{Postgres, Transaction};
use talent_world::{Profile, World, now, world};
use uuid::Uuid;

fn search(w: &World, fake: &Arc<FakeProvider>) -> TalentSearch {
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
    let clock = Arc::new(ManualClock::new(now()));
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        clock.clone(),
    )
    .with_provider(fake.clone())
    .with_authorization_pool(w.pool.clone());
    TalentSearch {
        pool: w.pool.clone(),
        embeddings: QueryEmbeddings {
            pool: w.pool.clone(),
            ai: Some(TalentAi {
                gateway,
                credentials,
            }),
            lock_timeout: Duration::from_secs(30),
        },
        geocoder: Arc::new(FixturePostalGeocoder),
        settings: SearchSettings {
            sealer: Sealer::new(&[7; 32], None),
            ..SearchSettings::ephemeral()
        },
        clock,
        lock_timeout: Duration::from_secs(30),
    }
}

/// Who asks, and with what.
struct Ask<'a> {
    text: &'a str,
    filter: SearchFilter,
    cursor: Option<&'a str>,
    limit: u32,
    unit: BusinessUnitId,
    user: UserId,
}

fn ask<'a>(w: &World, text: &'a str) -> Ask<'a> {
    Ask {
        text,
        filter: SearchFilter::default(),
        cursor: None,
        limit: 25,
        unit: w.unit,
        user: w.owner,
    }
}

async fn run(w: &World, service: &TalentSearch, ask: Ask<'_>) -> Result<Page, SearchError> {
    service
        .search(PageRequest {
            organization_id: w.org,
            business_unit_id: ask.unit,
            country: CountryCode::parse("BR").expect("a country"),
            distance_unit: ats_core::country_packs::DistanceUnit::Km,
            actor: Actor::User(ask.user),
            semantic_text: ask.text,
            filter: &ask.filter,
            cursor: ask.cursor,
            limit: ask.limit,
            request_id: Uuid::new_v4().to_string(),
            trace_id: None,
        })
        .await
}

fn shown(page: &Page) -> Vec<CandidateId> {
    page.hits.iter().map(|hit| hit.candidate_id).collect()
}

async fn count(w: &World, table: &str) -> i64 {
    let mut tx = w.raw().await;
    let sql = format!("SELECT count(*) FROM {table}");
    sqlx::query_scalar(&sql)
        .fetch_one(&mut *tx)
        .await
        .expect("a count")
}

async fn engineer(w: &World, months: i32) -> CandidateId {
    w.profile(Profile {
        words: "rust engineer",
        months,
        ..Profile::default()
    })
    .await
}

#[tokio::test]
async fn a_key_among_other_words_reaches_no_provider_and_writes_nothing() {
    let w = world().await;
    engineer(&w, 12).await;
    let fake = Arc::new(FakeProvider::new());
    let service = search(&w, &fake);

    for key in [
        "jane@example.test",
        "https://www.linkedin.com/in/jane-doe",
        "529.982.247-25",
        "+55 11 98765-4321",
        "11987654321",
        "jane\u{200b}@exam\u{ad}ple.test",
        "+55 11 9876\u{2060}5-4321",
        "５２９.９８２.２４７-２５",
    ] {
        let text = format!("senior developer {key} in the north");
        let refused = run(&w, &service, ask(&w, &text)).await;
        assert!(matches!(refused, Err(SearchError::IdentityKey(_))), "{key}");
        let mut chip = ask(&w, "developer");
        chip.filter.skills = vec![text.clone()];
        let refused = run(&w, &service, chip).await;
        assert!(matches!(refused, Err(SearchError::IdentityKey(_))), "{key}");
    }
    for blocked in ["developer, male only", "desenvolvedor, somente homens"] {
        let refused = run(&w, &service, ask(&w, blocked)).await;
        assert!(matches!(refused, Err(SearchError::Blocked(_))), "{blocked}");
    }

    assert!(fake.embed_requests().is_empty());
    for table in [
        "talent_query_embeddings",
        "ai_scoring_audit_logs",
        "audit_logs WHERE action = 'talent_pool.searched'",
    ] {
        assert_eq!(count(&w, table).await, 0, "{table}");
    }
}

#[tokio::test]
async fn a_short_number_and_a_decimal_are_neither_sent_nor_digested() {
    let w = world().await;
    // The short number is also a candidate's stored phone, as a national number of Brazil.
    engineer(&w, 12).await;
    let mut tx = w.raw().await;
    let stored =
        sqlx::query("UPDATE candidates SET phone = '+554321', phone_digest = sha256('+554321')")
            .execute(&mut *tx)
            .await
            .expect("a phone");
    assert_eq!(stored.rows_affected(), 1);
    tx.commit().await.expect("commit");
    for (text, reduced_without, reduced) in [
        ("java developer 4321", "4321", "java developer"),
        ("java level 1,5", "1,5", "java level"),
    ] {
        let fake = Arc::new(FakeProvider::new());
        run(&w, &search(&w, &fake), ask(&w, text))
            .await
            .expect("accepted");

        let sent = fake.embed_requests();
        assert_eq!(sent.len(), 1);
        let input = format!("{:?}", sent[0].inputs);
        assert!(input.contains("java"), "{input}");
        assert!(
            !input.contains(reduced_without) && !input.chars().any(|c| c.is_ascii_digit()),
            "{input}"
        );
        let mut tx = w.raw().await;
        let holding: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM talent_query_embeddings WHERE text_digest = $1",
        )
        .bind(Sha256::digest(text.as_bytes()).to_vec())
        .fetch_one(&mut *tx)
        .await
        .expect("a count");
        assert_eq!(holding, 0);
        let of_reduced: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM talent_query_embeddings WHERE text_digest = $1",
        )
        .bind(Sha256::digest(reduced.as_bytes()).to_vec())
        .fetch_one(&mut *tx)
        .await
        .expect("a count");
        assert_eq!(of_reduced, 1, "{reduced}");
    }
    assert_eq!(count(&w, "talent_query_embeddings").await, 2);
}

/// A transaction that holds a candidate's row, so the guard of a page waits for it.
async fn hold(w: &World, candidate: CandidateId) -> (Transaction<'static, Postgres>, i32) {
    let mut tx = w.raw().await;
    sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR NO KEY UPDATE")
        .bind(candidate.as_uuid())
        .execute(&mut *tx)
        .await
        .expect("a lock");
    let backend = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .expect("a backend");
    (tx, backend)
}

/// Returns once a backend waits for this holder.
async fn awaited(w: &World, backend: i32) {
    loop {
        let awaited: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(backend)
        .fetch_one(&w.pool)
        .await
        .expect("activity");
        if awaited {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// Returns once `count` backends of this database wait for a lock.
async fn lock_waiters(w: &World, count: i64) {
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&w.pool)
        .await
        .expect("activity");
        if waiting == count {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// Withdraws the candidate's consent in the holder's transaction, then releases.
async fn withdraw(mut tx: Transaction<'static, Postgres>, candidate: CandidateId) {
    sqlx::query(
        "INSERT INTO privacy_consents
         SELECT (jsonb_populate_record(g, jsonb_build_object('id', gen_random_uuid(),
             'action', 'withdrawn', 'expires_at', NULL,
             'occurred_at', g.occurred_at + interval '1 second'))).*
         FROM privacy_consents g WHERE g.candidate_id = $1 AND g.purpose = 'ai_scoring'",
    )
    .bind(candidate.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("a withdrawal");
    tx.commit().await.expect("release");
}

#[tokio::test]
async fn a_page_whose_every_attempt_drops_a_row_answers_busy_and_writes_nothing() {
    let w = world().await;
    let mut candidates = Vec::new();
    for months in 12..16 {
        candidates.push(engineer(&w, months).await);
    }
    // The guard locks in ascending ID order, so with these held one at a time, from the highest
    // down, each attempt stops at the next of them.
    candidates.sort_by_key(|id| std::cmp::Reverse(id.as_uuid()));
    let mut held = hold(&w, candidates[0]).await;
    let fake = Arc::new(FakeProvider::new());
    let service = search(&w, &fake);

    let withdrawals = async {
        for attempt in 0..2 {
            awaited(&w, held.1).await;
            // It queues behind the attempt's share lock.
            let next = hold(&w, candidates[attempt + 1]);
            let release = async {
                lock_waiters(&w, 2).await;
                withdraw(held.0, candidates[attempt]).await;
            };
            let (next, ()) = tokio::join!(next, release);
            held = next;
        }
        awaited(&w, held.1).await;
        withdraw(held.0, candidates[2]).await;
    };
    let (refused, ()) = tokio::join!(run(&w, &service, ask(&w, "engineer")), withdrawals);

    assert!(matches!(refused, Err(SearchError::Busy)));
    assert_eq!(count(&w, "ai_scoring_audit_logs").await, 0);
    assert_eq!(
        count(&w, "audit_logs WHERE action = 'talent_pool.searched'").await,
        0
    );
    let page = run(&w, &service, ask(&w, "engineer"))
        .await
        .expect("a page once the withdrawals have passed");
    assert_eq!(shown(&page), [candidates[3]]);
}

#[derive(Clone, Default)]
struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("the logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn an_attempt_after_a_repair_does_not_walk_the_index_again() {
    let w = world().await;
    let mut candidates = [engineer(&w, 12).await, engineer(&w, 24).await];
    candidates.sort_by_key(|id| id.as_uuid());
    let fake = Arc::new(FakeProvider::new().with_dimensions(768));
    let service = search(&w, &fake);
    // Fills the query cache, whose vector the profiles and the registry then take.
    run(&w, &service, ask(&w, "engineer"))
        .await
        .expect("a page");
    embed_profiles_as_the_cached_query(&w).await;
    let mut tx = w.raw().await;
    sqlx::query(
        "INSERT INTO talent_hnsw_indexes (id, organization_id, business_unit_id, config_digest,
             dimensions, state, created_at, state_changed_at)
         SELECT gen_random_uuid(), organization_id, business_unit_id, config_digest, dimensions,
             'ready', now(), now()
         FROM talent_query_embeddings",
    )
    .execute(&mut *tx)
    .await
    .expect("a ready index");
    tx.commit().await.expect("commit");

    let logs = Logs::default();
    let writer = logs.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .finish(),
    );
    // Two matches are fewer than a branch holds, so the first attempt repairs. Its guard then
    // waits for the held row, and drops it.
    let held = hold(&w, candidates[1]).await;
    let withdrawal = async {
        awaited(&w, held.1).await;
        withdraw(held.0, candidates[1]).await;
    };
    let (page, ()) = tokio::join!(run(&w, &service, ask(&w, "engineer")), withdrawal);

    assert_eq!(shown(&page.expect("the second attempt")), [candidates[0]]);
    let logged = String::from_utf8(logs.0.lock().expect("the logs").clone()).expect("UTF-8");
    for metric in [
        "talent_search_attempt_dropped_total",
        "talent_search_exact_fallback_total",
    ] {
        assert_eq!(logged.matches(metric).count(), 1, "{metric}: {logged}");
    }
}

#[tokio::test]
async fn pages_of_a_filter_only_search_follow_the_live_result_after_the_cursor() {
    let w = world().await;
    let mut tied = Vec::new();
    for _ in 0..4 {
        tied.push(engineer(&w, 24).await);
    }
    tied.sort_by_key(|id| id.as_uuid());
    let fake = Arc::new(FakeProvider::new());
    let service = search(&w, &fake);
    let by_filter = |cursor| {
        let mut request = ask(&w, "");
        request.filter.min_years = Some(1);
        request.cursor = cursor;
        request.limit = 2;
        request
    };

    let first = run(&w, &service, by_filter(None)).await.expect("page 1");
    let cursor = first.next_cursor.as_deref().expect("a next page");
    // Ties on experience are ordered by ID across the page boundary.
    assert_eq!(shown(&first), tied[..2]);
    w.consent(tied[0], Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    let ahead = engineer(&w, 120).await;
    let second = run(&w, &service, by_filter(Some(cursor)))
        .await
        .expect("page 2");

    assert_eq!(shown(&second), tied[2..]);
    assert_eq!(second.next_cursor, None);
    assert!(!shown(&second).contains(&ahead));
    let again = run(&w, &service, by_filter(None)).await.expect("page 1");
    assert_eq!(shown(&again), [ahead, tied[1]]);
}

#[tokio::test]
async fn a_cursor_opens_for_one_user_unit_filter_and_key() {
    let w = world().await;
    for months in 12..15 {
        engineer(&w, months).await;
    }
    let fake = Arc::new(FakeProvider::new());
    let service = search(&w, &fake);
    let paged = |cursor| {
        let mut request = ask(&w, "engineer");
        request.cursor = cursor;
        request.limit = 2;
        request
    };
    let first = run(&w, &service, paged(None)).await.expect("page 1");
    let cursor = first.next_cursor.expect("a next page");

    let other_user = testing::insert_user(
        &w.pool,
        w.org,
        "b@acme.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let other_unit = testing::create_business_unit(&w.pool, w.org, "other").await;
    let mut altered = cursor.clone();
    let last = altered.remove(altered.len() / 2);
    altered.insert(altered.len() / 2, if last == 'A' { 'B' } else { 'A' });
    let mut refusals = vec![
        paged(Some(&cursor)),
        paged(Some(&cursor)),
        paged(Some(&cursor)),
    ];
    refusals[0].user = other_user;
    refusals[1].unit = other_unit;
    refusals[2].filter.min_years = Some(1);
    refusals.push(paged(Some(&altered)));
    for request in refusals {
        let refused = run(&w, &service, request).await;
        assert!(matches!(refused, Err(SearchError::Cursor)));
    }

    let mut rotated = search(&w, &fake);
    rotated.settings.sealer = Sealer::new(&[8; 32], None);
    let refused = run(&w, &rotated, paged(Some(&cursor))).await;
    assert!(matches!(refused, Err(SearchError::Cursor)));
    rotated.settings.sealer = Sealer::new(&[8; 32], Some(&[7; 32]));
    let second = run(&w, &rotated, paged(Some(&cursor))).await;
    assert_eq!(second.expect("page 2").hits.len(), 1);
}

/// Each organization's pool size, who asks, whose unit the request names, and the text.
fn tenants() -> impl Strategy<Value = (Vec<usize>, usize, usize, &'static str)> {
    (
        prop::collection::vec(0usize..4, 2..=3),
        0usize..3,
        0usize..3,
        prop::sample::select(vec!["engineer", "rust engineer"]),
    )
        .prop_map(|(sizes, asking, named, text)| {
            let orgs = sizes.len();
            (sizes, asking % orgs, named % orgs, text)
        })
}

#[test]
fn a_search_reads_and_writes_only_its_own_organization() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let test_db = runtime.block_on(TestDatabase::create());
    let pool = runtime.block_on(async {
        let pool = db::connect(&test_db.settings()).await.expect("connect");
        db::migrate(&pool).await.expect("migrate");
        pool
    });
    let mut runner = TestRunner::new(Config {
        cases: 24,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(&tenants(), |(sizes, asking, named, text)| {
            runtime.block_on(async {
                let mut orgs = Vec::new();
                for size in sizes {
                    let slug = format!("org-{}", Uuid::new_v4().simple());
                    let (org, unit) = testing::create_organization(&pool, &slug).await;
                    let email = format!("owner@{slug}.test");
                    let owner =
                        testing::insert_user(&pool, org, &email, OrgRole::Owner, None).await;
                    let w = World::attach(pool.clone(), org, unit, owner, now());
                    let mut own = Vec::new();
                    for _ in 0..size {
                        own.push(engineer(&w, 12).await);
                    }
                    orgs.push((w, own));
                }
                let (w, own) = &orgs[asking];
                let mut request = ask(w, text);
                request.unit = orgs[named].0.unit;
                let page = run(w, &search(w, &Arc::new(FakeProvider::new())), request).await;

                let mut expected = if named == asking {
                    own.clone()
                } else {
                    Vec::new()
                };
                let (mut found, total) = match page {
                    Ok(page) => (shown(&page), page.total),
                    // Another organization's unit may be refused outright.
                    Err(_) if named != asking => (Vec::new(), 0),
                    Err(error) => panic!("a search of one's own unit: {error:?}"),
                };
                found.sort_by_key(|id| id.as_uuid());
                expected.sort_by_key(|id| id.as_uuid());
                assert_eq!(total, u32::try_from(expected.len()).expect("a total"));
                assert_eq!(found, expected);

                let mut tx = w.raw().await;
                for (index, (other, _)) in orgs.iter().enumerate() {
                    for table in [
                        "ai_scoring_audit_logs",
                        "talent_query_embeddings",
                        "audit_logs",
                    ] {
                        if index == asking {
                            continue;
                        }
                        let sql = format!(
                            "SELECT count(*) FROM {table} WHERE organization_id = $1{}",
                            if table == "audit_logs" {
                                " AND action = 'talent_pool.searched'"
                            } else {
                                ""
                            }
                        );
                        let rows: i64 = sqlx::query_scalar(&sql)
                            .bind(other.org.as_uuid())
                            .fetch_one(&mut *tx)
                            .await
                            .expect("a count");
                        assert_eq!(rows, 0, "{table}");
                    }
                }
            });
            Ok(())
        })
        .expect("no cross-tenant access");
}

/// Stores the vector of a cached query as the embedding of every profile of every unit, so that
/// the semantic branch of a search has each of them within reach.
async fn embed_profiles_as_the_cached_query(w: &World) {
    let mut tx = w.raw().await;
    let stored = sqlx::query(
        "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id,
             candidate_id, talent_profile_id, text_digest, model, dimensions, config_digest,
             embedding, ai_scoring_grant_id, talent_pool_grant_id)
         SELECT p.organization_id, p.business_unit_id, p.candidate_id, p.id, sha256('x'),
             q.model, q.dimensions, q.config_digest, q.embedding, p.ai_scoring_grant_id,
             p.talent_pool_grant_id
         FROM talent_profiles p
         CROSS JOIN (SELECT model, dimensions, config_digest, embedding
                     FROM talent_query_embeddings LIMIT 1) q",
    )
    .execute(&mut *tx)
    .await
    .expect("the embeddings");
    assert_eq!(stored.rows_affected(), 2);
    tx.commit().await.expect("commit");
}

/// The candidates that the AI audit rows of one unit name.
async fn recorded(w: &World, unit: BusinessUnitId) -> Vec<Uuid> {
    let mut tx = w.raw().await;
    sqlx::query_scalar(
        "SELECT DISTINCT candidate_id FROM ai_scoring_audit_logs WHERE business_unit_id = $1",
    )
    .bind(unit.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .expect("the entries")
}

#[tokio::test]
async fn a_search_reaches_only_the_candidates_of_its_own_unit() {
    let w = world().await;
    let second_unit = testing::create_business_unit(&w.pool, w.org, "Acme Two").await;
    let second = World::attach(w.pool.clone(), w.org, second_unit, w.owner, w.at);
    let profile = || Profile {
        words: "rust engineer",
        skill_keys: &["rust"],
        ..Profile::default()
    };
    let own = [
        (w.unit, w.profile(profile()).await),
        (second_unit, second.profile(profile()).await),
    ];
    let fake = Arc::new(FakeProvider::new());
    let service = search(&w, &fake);
    // No profile has these words, and none has a vector yet: this only caches the query.
    let cached = run(&w, &service, ask(&w, "gardener"))
        .await
        .expect("a page");
    assert_eq!(cached.total, 0);
    embed_profiles_as_the_cached_query(&w).await;

    let chips = SearchFilter {
        skills: vec!["rust".to_owned()],
        ..SearchFilter::default()
    };
    for (branch, text, filter) in [
        // Only the vectors can match these words.
        ("semantic", "gardener", SearchFilter::default()),
        ("text", "rust engineer", SearchFilter::default()),
        ("filters only", "", chips),
    ] {
        for (unit, candidate) in own {
            let mut asked = ask(&w, text);
            asked.unit = unit;
            asked.filter = filter.clone();
            let page = run(&w, &service, asked).await.expect("a page");

            assert_eq!(shown(&page), [candidate], "{branch}");
            assert_eq!(page.total, 1, "{branch}");
            assert_eq!(recorded(&w, unit).await, [candidate.as_uuid()], "{branch}");
        }
    }
}

/// The candidates a lookup of `key` in `unit` answers to the owner of `w`'s organization;
/// `None` when it is refused.
async fn look_up(w: &World, unit: BusinessUnitId, key: &str) -> Option<Vec<CandidateId>> {
    let digest_keys = testing::digest_keys();
    let lookup = TalentLookup {
        pool: &w.pool,
        digest_keys: &digest_keys,
        lock_timeout: Duration::from_secs(30),
    };
    let request = LookupRequest {
        organization_id: w.org,
        business_unit_id: unit,
        country: CountryCode::parse("US").expect("a country"),
        actor: Actor::User(w.owner),
        key,
        trace_id: None,
    };
    let found = lookup
        .lookup(request, |_: KeyKind| true, now())
        .await
        .ok()?;
    Some(found.matches.iter().map(|m| m.candidate_id).collect())
}

async fn email_of(w: &World, candidate: CandidateId) -> String {
    let mut tx = w.raw().await;
    sqlx::query_scalar("SELECT email FROM candidates WHERE id = $1")
        .bind(candidate.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .expect("an email")
}

#[test]
fn a_lookup_reads_and_writes_only_its_own_organization() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let test_db = runtime.block_on(TestDatabase::create());
    let pool = runtime.block_on(async {
        let pool = db::connect(&test_db.settings()).await.expect("connect");
        db::migrate(&pool).await.expect("migrate");
        pool
    });
    let mut runner = TestRunner::new(Config {
        cases: 12,
        failure_persistence: None,
        ..Config::default()
    });
    let sizes = (prop::collection::vec(1usize..3, 2..=3), 0usize..3);
    runner
        .run(&sizes, |(sizes, asking)| {
            runtime.block_on(async {
                let mut orgs = Vec::new();
                for size in sizes {
                    let slug = format!("org-{}", Uuid::new_v4().simple());
                    let (org, unit) = testing::create_organization(&pool, &slug).await;
                    let email = format!("owner@{slug}.test");
                    let owner =
                        testing::insert_user(&pool, org, &email, OrgRole::Owner, None).await;
                    let w = World::attach(pool.clone(), org, unit, owner, now());
                    let mut own = Vec::new();
                    for _ in 0..size {
                        own.push(engineer(&w, 12).await);
                    }
                    orgs.push((w, own));
                }
                let asking = asking % orgs.len();
                let (w, own) = &orgs[asking];
                for &candidate in own {
                    let key = email_of(w, candidate).await;
                    assert_eq!(look_up(w, w.unit, &key).await, Some(vec![candidate]));
                }
                for (index, (other, theirs)) in orgs.iter().enumerate() {
                    if index == asking {
                        continue;
                    }
                    let key = email_of(other, theirs[0]).await;
                    assert_eq!(look_up(w, w.unit, &key).await, Some(Vec::new()));
                    // Another organization's unit may be refused outright.
                    let named = look_up(w, other.unit, &key).await;
                    assert_eq!(named.unwrap_or_default(), Vec::new());

                    let mut tx = w.raw().await;
                    let rows: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM audit_logs
                         WHERE organization_id = $1 AND action = 'talent_pool.key_looked_up'",
                    )
                    .bind(other.org.as_uuid())
                    .fetch_one(&mut *tx)
                    .await
                    .expect("a count");
                    assert_eq!(rows, 0);
                }
            });
            Ok(())
        })
        .expect("no cross-tenant access");
}

#[tokio::test]
async fn a_key_changed_while_the_lookup_waits_for_its_holder_finds_nobody() {
    let w = world().await;
    let candidate = engineer(&w, 12).await;
    let key = email_of(&w, candidate).await;
    let (mut held, backend) = hold(&w, candidate).await;

    let changed = async {
        awaited(&w, backend).await;
        sqlx::query("UPDATE candidates SET email = 'new@acme.test' WHERE id = $1")
            .bind(candidate.as_uuid())
            .execute(&mut *held)
            .await
            .expect("a new key");
        held.commit().await.expect("commit");
    };
    let (found, ()) = tokio::join!(look_up(&w, w.unit, &key), changed);

    assert_eq!(found, Some(Vec::new()));
}
