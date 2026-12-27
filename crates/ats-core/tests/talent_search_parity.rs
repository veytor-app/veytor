//! The proofs of spec §6.8 against the database: the statement's full ordered result is the
//! reference searcher's, it holds no candidate outside the talent pool, the page shows the same
//! candidates, the insertion order of rows changes nothing, and removing a filter never drops a
//! candidate.

use std::sync::Arc;

use ats_core::ai::{
    EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway,
    ManualClock,
};
use ats_core::auth::OrgRole;
use ats_core::country_packs::{CountryCode, DistanceUnit};
use ats_core::db;
use ats_core::geo::{FixturePostalGeocoder, LatLon};
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId, UserId};
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::privacy::audit::Actor;
use ats_core::talent::page::{PageRequest, SearchFilter, TalentSearch};
use ats_core::talent::query_embedding::QueryEmbeddings;
use ats_core::talent::search::{
    BRANCH_DEPTH, Filters, MAX_RESULTS, PayCeiling, QueryVector, RRF_K, SearchQuery, ranked,
};
use ats_core::talent::settings::SearchSettings;
use ats_core::testing::{self, TestDatabase};
use ats_diff_oracle::talent_search::{self as oracle, Action, Purpose};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const DIGEST: &str = "abababababababababababababababababababababababababababababababab";
const OTHER_DIGEST: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
/// The dimensions of the parity pool's vectors (ADR 0012 §4).
const DIMENSIONS: usize = 768;
const QUERY_SEED: u64 = 0;
const CENTRE: (f64, f64) = (37.0, -122.0);
const MIN_VERSION: u32 = 2;

fn now() -> Timestamp {
    "2026-07-28T10:00:00Z".parse().expect("a timestamp")
}

fn ago(seconds: i64) -> Timestamp {
    now() - SignedDuration::from_secs(seconds)
}

/// What the ledger of one purpose says.
#[derive(Debug, Clone, Copy, PartialEq)]
enum History {
    Never,
    Granted,
    Withdrawn,
    /// Granted, withdrawn and granted again; the profile holds the new grant or the old one.
    Regranted {
        stale: bool,
    },
    ExpiredNotSwept,
    BelowMinimum,
}

#[derive(Debug, Clone)]
struct Person {
    pool: History,
    scoring: History,
    anonymized: bool,
    erasure_scheduled: bool,
    skills: Vec<&'static str>,
    months: i32,
    country: Option<&'static str>,
    /// Degrees from the centre.
    offset: Option<(i8, i8)>,
    words: Vec<&'static str>,
    /// The seed of the vector, and whether under the search's configuration.
    embedding: Option<(u64, bool)>,
    pay: Option<(i64, &'static str, &'static str)>,
    contracts: Vec<&'static str>,
}

#[derive(Debug, Clone)]
struct Ask {
    skills: Vec<&'static str>,
    min_years: Option<i32>,
    max_years: Option<i32>,
    country: Option<&'static str>,
    radius_km: Option<u16>,
    pay: Option<i64>,
    contracts: Vec<&'static str>,
    text: Option<&'static str>,
    semantic: bool,
}

fn history() -> impl Strategy<Value = History> {
    prop_oneof![
        12 => Just(History::Granted),
        1 => Just(History::Never),
        1 => Just(History::Withdrawn),
        1 => any::<bool>().prop_map(|stale| History::Regranted { stale }),
        1 => Just(History::ExpiredNotSwept),
        1 => Just(History::BelowMinimum),
    ]
}

fn words() -> impl Strategy<Value = Vec<&'static str>> {
    prop::collection::vec(
        prop::sample::select(vec!["rust", "engineer", "java", "manager", "nurse"]),
        1..6,
    )
}

fn person() -> impl Strategy<Value = Person> {
    let consent = (
        history(),
        history(),
        prop::bool::weighted(0.04),
        prop::bool::weighted(0.04),
    );
    let profile = (
        prop::sample::subsequence(vec!["go", "rust", "sql"], 0..=3),
        0i32..240,
        prop::option::of(prop::sample::select(vec!["BR", "US"])),
        prop::option::of((-3i8..=3, -3i8..=3)),
        words(),
        prop::option::weighted(
            0.8,
            (
                prop_oneof![1 => 1u64..4, 9 => any::<u64>()],
                prop::bool::weighted(0.9),
            ),
        ),
    );
    let preferences = (
        prop::option::of((
            0i64..2_000,
            prop::sample::select(vec!["USD", "BRL"]),
            prop::sample::select(vec!["year", "month", "week", "day", "hour"]),
        )),
        prop::sample::subsequence(vec!["contractor", "full_time", "part_time"], 0..=2),
    );
    (consent, profile, preferences).prop_map(|(consent, profile, preferences)| Person {
        pool: consent.0,
        scoring: consent.1,
        anonymized: consent.2,
        erasure_scheduled: consent.3,
        skills: profile.0,
        months: profile.1,
        country: profile.2,
        offset: profile.3,
        words: profile.4,
        embedding: profile.5,
        pay: preferences.0,
        contracts: preferences.1,
    })
}

fn ask() -> impl Strategy<Value = Ask> {
    let filters = (
        prop::sample::subsequence(vec!["go", "rust"], 0..=1),
        prop::option::weighted(0.3, 0i32..10),
        prop::option::weighted(0.3, 5i32..20),
        prop::option::weighted(0.2, prop::sample::select(vec!["BR", "US"])),
        prop::option::weighted(0.2, 20u16..400),
        prop::option::weighted(0.3, 0i64..200_000),
        prop::sample::subsequence(vec!["contractor", "full_time"], 0..=1),
    );
    let branches = (
        prop::option::of(prop::sample::select(vec![
            "rust",
            "engineer manager",
            "nurse",
        ])),
        any::<bool>(),
    );
    (filters, branches).prop_map(|(f, (text, semantic))| Ask {
        skills: f.0,
        min_years: f.1,
        max_years: f.2,
        country: f.3,
        radius_km: f.4,
        pay: f.5,
        contracts: f.6,
        text,
        semantic,
    })
}

fn periods(period: &str) -> i64 {
    match period {
        "year" => 1,
        "month" => 12,
        "week" => 52,
        "day" => 260,
        _ => 2_080,
    }
}

/// Integer components from -16 to 16 (ADR 0012 §4): every dot product and squared norm is an
/// integer that `float` holds exactly, so both sides compute the same distance, bit for bit.
fn vector(seed: u64) -> Vec<f32> {
    let mut state = seed;
    (0..DIMENSIONS)
        .map(|_| {
            // SplitMix64.
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            let component = i16::try_from((z ^ (z >> 31)) % 33).expect("small") - 16;
            f32::from(component)
        })
        .collect()
}

/// The ledger rows of one purpose, and the grant the profile was built under.
fn ledger(history: History, purpose: Purpose) -> (Vec<oracle::ConsentRow>, Option<Uuid>) {
    let row = |action, notice_version, expires_at: Option<Timestamp>, at| oracle::ConsentRow {
        id: Uuid::new_v4(),
        purpose,
        action,
        notice_version,
        // A talent pool grant always expires.
        expires_at: expires_at.or_else(|| {
            (action == Action::Granted && purpose == Purpose::TalentPool)
                .then(|| now() + SignedDuration::from_hours(24))
        }),
        occurred_at: at,
    };
    let granted = |at| row(Action::Granted, MIN_VERSION, None, at);
    let rows = match history {
        History::Never => Vec::new(),
        History::Granted => vec![granted(ago(60))],
        History::Withdrawn => vec![
            granted(ago(60)),
            row(Action::Withdrawn, MIN_VERSION, None, ago(30)),
        ],
        History::Regranted { .. } => vec![
            granted(ago(60)),
            row(Action::Withdrawn, MIN_VERSION, None, ago(30)),
            granted(ago(10)),
        ],
        History::ExpiredNotSwept => vec![row(Action::Granted, MIN_VERSION, Some(ago(1)), ago(60))],
        History::BelowMinimum => vec![row(Action::Granted, MIN_VERSION - 1, None, ago(60))],
    };
    let built = match history {
        History::Regranted { stale: false } => rows.last(),
        _ => rows.first(),
    }
    .map(|row| row.id);
    (rows, built)
}

fn reference(people: &[Person], ids: &[Uuid]) -> oracle::ReferenceInMemoryHybridSearcher {
    let pool = people
        .iter()
        .zip(ids)
        .map(|(person, &id)| {
            let (mut rows, pool_grant) = ledger(person.pool, Purpose::TalentPool);
            let (scoring, scoring_grant) = ledger(person.scoring, Purpose::AiScoring);
            rows.extend(scoring);
            oracle::Candidate {
                id,
                anonymized: person.anonymized,
                erasure_scheduled: person.erasure_scheduled,
                ledger: rows,
                desired_pay: person
                    .pay
                    .map(|(cents, currency, period)| oracle::DesiredPay {
                        min_cents: cents * 100,
                        currency: currency.to_owned(),
                        periods_per_year: periods(period),
                    }),
                desired_contract_types: person.contracts.iter().map(|&c| c.to_owned()).collect(),
                // A profile is built only under two grants.
                profile: pool_grant
                    .zip(scoring_grant)
                    .map(|(pool, scoring)| oracle::Profile {
                        talent_pool_grant: pool,
                        ai_scoring_grant: scoring,
                        skill_keys: person.skills.iter().map(|&s| s.to_owned()).collect(),
                        experience_months: person.months,
                        country_code: person.country.map(str::to_owned),
                        point: person.offset.map(|(lat, lon)| {
                            (CENTRE.0 + f64::from(lat), CENTRE.1 + f64::from(lon))
                        }),
                        embedding: person.embedding.map(|(seed, current)| oracle::Embedding {
                            config_digest: if current { DIGEST } else { OTHER_DIGEST }.to_owned(),
                            vector: vector(seed),
                        }),
                        text_score: None,
                    }),
            }
        })
        .collect();
    oracle::ReferenceInMemoryHybridSearcher { pool }
}

struct Tenant {
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
}

async fn database() -> (TestDatabase, PgPool) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query(
        "INSERT INTO consent_notice_minimums (country_code, purpose, min_version)
         VALUES ('US', 'talent_pool', $1), ('US', 'ai_scoring', $1)
         ON CONFLICT (country_code, purpose) DO UPDATE SET min_version = EXCLUDED.min_version",
    )
    .bind(i32::try_from(MIN_VERSION).expect("small"))
    .execute(&mut *tx)
    .await
    .expect("the minimums");
    tx.commit().await.expect("commit");
    (test_db, pool)
}

async fn tenant(pool: &PgPool) -> Tenant {
    let slug = format!("org-{}", Uuid::new_v4().simple());
    let (org, unit) = testing::create_organization(pool, &slug).await;
    let email = format!("owner@{slug}.test");
    let owner = testing::insert_user(pool, org, &email, OrgRole::Owner, None).await;
    Tenant { org, unit, owner }
}

/// Stores the pool in one statement per table, in the order of `searcher.pool`.
async fn store(
    pool: &PgPool,
    tenant: &Tenant,
    searcher: &oracle::ReferenceInMemoryHybridSearcher,
    words: &dyn Fn(Uuid) -> String,
) {
    let micros = |at: Timestamp| at.to_string();
    let mut rows = Vec::new();
    let mut consents = Vec::new();
    for candidate in &searcher.pool {
        let pay = candidate.desired_pay.as_ref();
        let period = pay.map(|p| match p.periods_per_year {
            1 => "year",
            12 => "month",
            52 => "week",
            260 => "day",
            _ => "hour",
        });
        let profile = candidate.profile.as_ref();
        let embedding = profile.and_then(|p| p.embedding.as_ref());
        rows.push(json!({
            "id": candidate.id,
            "document": Uuid::new_v4(),
            "parse": Uuid::new_v4(),
            "profile": Uuid::new_v4(),
            "built": profile.is_some(),
            "anonymized": candidate.anonymized,
            "erasure": candidate.erasure_scheduled,
            "pay": pay.map(|p| p.min_cents),
            "currency": pay.map(|p| &p.currency),
            "period": period,
            "contracts": candidate.desired_contract_types,
            "pool_grant": profile.map(|p| p.talent_pool_grant),
            "scoring_grant": profile.map(|p| p.ai_scoring_grant),
            "words": words(candidate.id),
            "skills": profile.map(|p| &p.skill_keys),
            "months": profile.map(|p| p.experience_months),
            "country": profile.and_then(|p| p.country_code.as_ref()),
            "latitude": profile.and_then(|p| p.point).map(|p| p.0),
            "longitude": profile.and_then(|p| p.point).map(|p| p.1),
            "digest": embedding.map(|e| &e.config_digest),
            "vector": embedding.map(|e| json!(e.vector).to_string()),
        }));
        for row in &candidate.ledger {
            consents.push(json!({
                "id": row.id,
                "candidate": candidate.id,
                "purpose": match row.purpose {
                    Purpose::TalentPool => "talent_pool",
                    Purpose::AiScoring => "ai_scoring",
                },
                "action": match row.action {
                    Action::Granted => "granted",
                    Action::Withdrawn => "withdrawn",
                    Action::Expired => "expired",
                },
                "version": row.notice_version,
                "expires_at": row.expires_at.map(micros),
                "occurred_at": micros(row.occurred_at),
            }));
        }
    }
    let rows = Value::Array(rows);
    let records = "jsonb_to_recordset($3) AS r(id uuid, document uuid, parse uuid, profile uuid,
        built bool, anonymized bool, pay bigint, currency text, period text, contracts text[],
        pool_grant uuid, scoring_grant uuid, words text, skills text[], months int,
        country text, latitude float8, longitude float8, digest text, vector text,
        erasure bool)";
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let candidates = format!(
        "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email,
             created_by, last_activity_at, retention_until, created_at, desired_pay_min_cents,
             desired_pay_currency, desired_pay_period, desired_contract_types)
         SELECT r.id, $1, $2, 'Ana Souza', r.id || '@example.test',
             jsonb_build_object('kind', 'user', 'id', $4::text), now(), now(), now(), r.pay,
             r.currency, r.period, r.contracts
         FROM {records}"
    );
    sqlx::query(&candidates)
        .bind(tenant.org.as_uuid())
        .bind(tenant.unit.as_uuid())
        .bind(&rows)
        .bind(tenant.owner.to_string())
        .execute(&mut *tx)
        .await
        .expect("candidates");
    sqlx::query(
        "INSERT INTO privacy_consents (id, organization_id, business_unit_id, candidate_id,
             purpose, action, notice_pack_id, notice_version, notice_sha256, locale, source,
             expires_at, occurred_at)
         SELECT r.id, $1, $2, r.candidate, r.purpose, r.action, 'generic', r.version,
             repeat('a', 64), 'en-US', 'portal', r.expires_at, r.occurred_at
         FROM jsonb_to_recordset($3) AS r(id uuid, candidate uuid, purpose text, action text,
             version int, expires_at timestamptz, occurred_at timestamptz)",
    )
    .bind(tenant.org.as_uuid())
    .bind(tenant.unit.as_uuid())
    .bind(Value::Array(consents))
    .execute(&mut *tx)
    .await
    .expect("consents");
    for insert in [
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             kind, object_key, content_kind, size_bytes, sha256, created_at, channel)
         SELECT r.document, $1, $2, r.id, 'resume', 'key/' || r.document, 'pdf', 10,
             repeat('a', 64), now(), 'staff_upload' FROM RECORDS WHERE r.built",
        "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
             document_id, status, extractor, parser_version, source_text, source_text_sha256,
             parsed_profile_json, consent_grant_id, received_on, created_at)
         SELECT r.parse, $1, $2, r.id, r.document, 'succeeded', 'pdf_text', 'rp1', 'text',
             sha256('text'), '{}', r.scoring_grant, '2026-07-01', now()
         FROM RECORDS WHERE r.built",
        "INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
             resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config,
             search_document, skill_keys, experience_months, country_code, latitude, longitude,
             location_source, index_version, built_from_digest, refreshed_at)
         SELECT r.profile, $1, $2, r.id, r.parse, r.scoring_grant, r.pool_grant, 'english',
             to_tsvector('english', r.words), r.skills, r.months, r.country, r.latitude,
             r.longitude, CASE WHEN r.latitude IS NOT NULL THEN 'candidate' END, 1, sha256('x'),
             now() FROM RECORDS WHERE r.built",
        "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id, candidate_id,
             talent_profile_id, text_digest, model, dimensions, config_digest, embedding,
             ai_scoring_grant_id, talent_pool_grant_id)
         SELECT $1, $2, r.id, r.profile, sha256('x'), 'fake-embed', vector_dims(r.vector::vector),
             r.digest,
             r.vector::vector, r.scoring_grant, r.pool_grant
         FROM RECORDS WHERE r.built AND r.vector IS NOT NULL",
        "INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id,
             kind, status, requested_by, due_at, execute_after, created_at)
         SELECT gen_random_uuid(), $1, $2, r.id, 'erasure', 'scheduled', 'candidate', now(),
             now(), now() FROM RECORDS WHERE r.erasure",
        // Anonymized after the rows exist, as a real one is.
        "UPDATE candidates c SET full_name = NULL, email = NULL, anonymized_at = now()
         FROM RECORDS WHERE r.anonymized AND c.id = r.id AND c.organization_id = $1
             AND c.business_unit_id = $2",
    ] {
        sqlx::query(&insert.replace("RECORDS", records))
            .bind(tenant.org.as_uuid())
            .bind(tenant.unit.as_uuid())
            .bind(&rows)
            .execute(&mut *tx)
            .await
            .expect("the pool");
    }
    tx.commit().await.expect("commit");
}

/// What the reference takes from PostgreSQL: the text rank of every matching profile.
async fn text_scores(
    pool: &PgPool,
    tenant: &Tenant,
    text: &str,
    searcher: &mut oracle::ReferenceInMemoryHybridSearcher,
) {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let scores: Vec<(Uuid, f32)> = sqlx::query_as(
        "SELECT candidate_id, ts_rank_cd('{0.1,0.2,0.4,1.0}'::real[], search_document,
             talvoro_or_tsquery(text_config::regconfig, $3), 33)
         FROM talent_profiles
         WHERE organization_id = $1 AND business_unit_id = $2
             AND search_document @@ talvoro_or_tsquery(text_config::regconfig, $3)",
    )
    .bind(tenant.org.as_uuid())
    .bind(tenant.unit.as_uuid())
    .bind(text)
    .fetch_all(&mut *tx)
    .await
    .expect("the text ranks");
    for candidate in &mut searcher.pool {
        if let Some(profile) = &mut candidate.profile {
            profile.text_score = scores
                .iter()
                .find(|(id, _)| *id == candidate.id)
                .map(|(_, score)| *score);
        }
    }
}

fn query(ask: &Ask, searcher: &oracle::ReferenceInMemoryHybridSearcher) -> oracle::Query {
    // A boundary within 1e-6 km of a profile could be judged differently by the two.
    let radius = ask.radius_km.map(|km| {
        let mut radius = f64::from(km);
        while searcher.pool.iter().any(|c| {
            c.profile
                .as_ref()
                .and_then(|p| p.point)
                .is_some_and(|point| (oracle::haversine_km(CENTRE, point) - radius).abs() < 1e-6)
        }) {
            radius += 0.001;
        }
        radius
    });
    let owned = |list: &[&str]| list.iter().map(|&v| v.to_owned()).collect::<Vec<_>>();
    oracle::Query {
        now: now(),
        min_notice_versions: [MIN_VERSION; 2],
        filters: oracle::Filters {
            skill_keys: owned(&ask.skills),
            min_years: ask.min_years,
            max_years: ask.max_years,
            country_code: ask.country.filter(|_| radius.is_none()).map(str::to_owned),
            within: radius.map(|radius| (CENTRE, radius)),
            pay: ask.pay.map(|cents| oracle::PayCeiling {
                max_cents: cents * 100,
                currency: "USD".to_owned(),
                periods_per_year: 1,
            }),
            contract_types: owned(&ask.contracts),
        },
        has_text: ask.text.is_some(),
        vector: ask.semantic.then(|| oracle::Embedding {
            config_digest: DIGEST.to_owned(),
            vector: vector(QUERY_SEED),
        }),
    }
}

/// The whole result of the production statement.
async fn statement(
    pool: &PgPool,
    tenant: &Tenant,
    text: Option<&str>,
    query: &oracle::Query,
    without_job: Option<JobId>,
) -> Vec<oracle::Found> {
    let filters = &query.filters;
    let mut tx = testing::tenant_tx(pool, tenant.org).await;
    let result = ranked(
        &mut tx,
        &SearchQuery {
            business_unit_id: tenant.unit,
            now: query.now,
            filters: Filters {
                skill_keys: &filters.skill_keys,
                min_years: filters.min_years,
                max_years: filters.max_years,
                country_code: filters.country_code.as_deref(),
                within: filters.within.map(|((latitude, longitude), radius)| {
                    (
                        LatLon {
                            latitude,
                            longitude,
                        },
                        radius,
                    )
                }),
                pay: filters.pay.as_ref().map(|pay| PayCeiling {
                    max_cents: pay.max_cents,
                    currency: &pay.currency,
                    periods_per_year: pay.periods_per_year,
                }),
                contract_types: &filters.contract_types,
                without_job,
            },
            text,
            vector: query.vector.as_ref().map(|v| QueryVector {
                values: &v.vector,
                config_digest: &v.config_digest,
            }),
            after: None,
            rows: 200,
            exact_only: true,
        },
    )
    .await
    .expect("the statement");
    assert_eq!(result.total as usize, result.candidates.len());
    result
        .candidates
        .into_iter()
        .map(|row| oracle::Found {
            id: row.key.candidate_id.as_uuid(),
            k1: row.key.k1,
            k2: row.key.k2,
            semantic_rank: row.semantic.as_ref().map(|s| s.rank),
            distance: row.semantic.map(|s| s.distance),
            text_rank: row.text_rank,
        })
        .collect()
}

/// The first page of a search by filter alone, through the guard.
async fn page(pool: &PgPool, tenant: &Tenant) -> Vec<Uuid> {
    let credentials = Arc::new(DbCredentialResolver::new(pool.clone(), None).with_fallback(
        CredentialsFallback::Env,
        EnvCredentialResolver::from_lookup(|_| None).expect("no provider"),
    ));
    let clock = Arc::new(ManualClock::new(now()));
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        clock.clone(),
    )
    .with_provider(Arc::new(FakeProvider::new()))
    .with_authorization_pool(pool.clone());
    let service = TalentSearch {
        pool: pool.clone(),
        embeddings: QueryEmbeddings {
            pool: pool.clone(),
            ai: Some(ats_core::talent::jobs::TalentAi {
                gateway,
                credentials,
            }),
            lock_timeout: std::time::Duration::from_secs(30),
        },
        geocoder: Arc::new(FixturePostalGeocoder),
        settings: SearchSettings::ephemeral(),
        clock,
        lock_timeout: std::time::Duration::from_secs(30),
    };
    let filter = SearchFilter {
        min_years: Some(0),
        ..SearchFilter::default()
    };
    let page = service
        .search(PageRequest {
            organization_id: tenant.org,
            business_unit_id: tenant.unit,
            country: CountryCode::parse("US").expect("a country"),
            distance_unit: DistanceUnit::Km,
            actor: Actor::User(tenant.owner),
            semantic_text: "",
            filter: &filter,
            cursor: None,
            limit: 50,
            request_id: Uuid::new_v4().to_string(),
            trace_id: None,
        })
        .await
        .expect("a page");
    page.hits
        .iter()
        .map(|hit| hit.candidate_id.as_uuid())
        .collect()
}

fn runner(cases: u32) -> TestRunner {
    TestRunner::new(Config {
        cases,
        failure_persistence: None,
        max_shrink_iters: 64,
        ..Config::default()
    })
}

fn case(max: usize) -> impl Strategy<Value = (Vec<Person>, Ask)> {
    let size = prop_oneof![9 => 0..40usize, 1 => 200..=max];
    (
        size.prop_flat_map(|size| prop::collection::vec(person(), size)),
        ask(),
    )
}

/// The reference has its own constants; a drift of either side fails here.
#[test]
fn the_reference_and_production_agree_on_the_constants() {
    assert_eq!(oracle::RRF_K, RRF_K);
    assert_eq!(oracle::BRANCH_DEPTH as i64, BRANCH_DEPTH);
    assert_eq!(oracle::MAX_RESULTS as i64, MAX_RESULTS);
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let (_db, pool) = runtime.block_on(database());
    // Half a great circle is pi times the radius the database uses.
    let half: f64 = runtime.block_on(async {
        sqlx::query_scalar("SELECT talvoro_haversine_km(0, 0, 0, 180)")
            .fetch_one(&pool)
            .await
            .expect("a distance")
    });
    assert!((half / std::f64::consts::PI - oracle::EARTH_RADIUS_KM).abs() < 1e-9);
}

/// Parity on the full ordered result, and no candidate outside the talent pool.
#[test]
fn the_statement_and_the_page_answer_as_the_reference_does() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let (_db, pool) = runtime.block_on(database());
    runner(256)
        .run(&case(300), |(people, ask)| {
            runtime.block_on(async {
                let tenant = tenant(&pool).await;
                let ids: Vec<Uuid> = people.iter().map(|_| Uuid::new_v4()).collect();
                let mut searcher = reference(&people, &ids);
                let words = |id| {
                    let at = ids.iter().position(|other| *other == id).expect("listed");
                    people[at].words.join(" ")
                };
                store(&pool, &tenant, &searcher, &words).await;
                if let Some(text) = ask.text {
                    text_scores(&pool, &tenant, text, &mut searcher).await;
                }
                let query = query(&ask, &searcher);

                let found = statement(&pool, &tenant, ask.text, &query, None).await;

                assert_eq!(found, searcher.search(&query));
                for row in &found {
                    let candidate = searcher.pool.iter().find(|c| c.id == row.id);
                    assert!(oracle::in_pool(candidate.expect("listed"), &query));
                }
                let by_filter = oracle::Query {
                    filters: oracle::Filters {
                        min_years: Some(0),
                        ..oracle::Filters::default()
                    },
                    has_text: false,
                    vector: None,
                    ..query
                };
                let expected: Vec<Uuid> = searcher
                    .search(&by_filter)
                    .iter()
                    .take(50)
                    .map(|f| f.id)
                    .collect();
                assert_eq!(page(&pool, &tenant).await, expected);
            });
            Ok(())
        })
        .expect("parity with the reference");
}

/// A job of `tenant` that has decided on `decided`, by a dismissal or an add.
async fn decided_job(pool: &PgPool, tenant: &Tenant, decided: &[Uuid]) -> JobId {
    let job = testing::pipeline::insert_job(pool, tenant.org, tenant.unit).await;
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query(
        "WITH run AS (
             INSERT INTO talent_rediscovery_runs (id, organization_id, business_unit_id, job_id,
                 trigger, opened_at, criteria_digest, query_digest, status, created_at)
             VALUES (gen_random_uuid(), $1, $2, $3, 'job_opened', now(), sha256('c'),
                 sha256('q'), 'succeeded', now())
             RETURNING id)
         INSERT INTO rediscovery_suggestions (id, organization_id, business_unit_id, job_id,
             candidate_id, run_id, rank, status, justification, ai_scoring_grant_id,
             talent_pool_grant_id, ai_audit_entry_id, created_at)
         SELECT gen_random_uuid(), $1, $2, $3, candidate, run.id, 1,
             CASE WHEN n % 2 = 0 THEN 'dismissed' ELSE 'added' END, '{}', gen_random_uuid(),
             gen_random_uuid(), gen_random_uuid(), now()
         FROM run, unnest($4::uuid[]) WITH ORDINALITY AS decided(candidate, n)",
    )
    .bind(tenant.org.as_uuid())
    .bind(tenant.unit.as_uuid())
    .bind(job)
    .bind(decided)
    .execute(&mut *tx)
    .await
    .expect("the decisions");
    tx.commit().await.expect("commit");
    JobId::from_uuid(job)
}

/// A rediscovery run's ranking is the reference's over the pool without its exclusions.
#[test]
fn a_runs_ranking_leaves_out_the_decided_candidates_as_the_reference_does() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let (_db, pool) = runtime.block_on(database());
    let pools = (
        prop::collection::vec((person(), any::<bool>()), 0..60),
        ask(),
    );
    runner(64)
        .run(&pools, |(drawn, ask)| {
            runtime.block_on(async {
                let tenant = tenant(&pool).await;
                let (people, excluded): (Vec<Person>, Vec<bool>) = drawn.into_iter().unzip();
                let ids: Vec<Uuid> = people.iter().map(|_| Uuid::new_v4()).collect();
                let mut searcher = reference(&people, &ids);
                let words = |id| {
                    let at = ids.iter().position(|other| *other == id).expect("listed");
                    people[at].words.join(" ")
                };
                store(&pool, &tenant, &searcher, &words).await;
                if let Some(text) = ask.text {
                    text_scores(&pool, &tenant, text, &mut searcher).await;
                }
                let decided: Vec<Uuid> = ids
                    .iter()
                    .zip(&excluded)
                    .filter_map(|(id, excluded)| excluded.then_some(*id))
                    .collect();
                let job = decided_job(&pool, &tenant, &decided).await;
                let query = query(&ask, &searcher);

                let found = statement(&pool, &tenant, ask.text, &query, Some(job)).await;

                searcher.pool.retain(|c| !decided.contains(&c.id));
                assert_eq!(found, searcher.search(&query));
            });
            Ok(())
        })
        .expect("parity with the reference");
}

/// The same pool inserted in two orders answers the same, and dropping every filter keeps every
/// candidate that passed them.
#[test]
fn insertion_order_changes_nothing_and_fewer_filters_drop_nobody() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let (_first_db, first) = runtime.block_on(database());
    let (_second_db, second) = runtime.block_on(database());
    let pool = prop::collection::vec(person(), 0..60);
    runner(32)
        .run(&(pool, ask()), |(people, ask)| {
            runtime.block_on(async {
                let ids: Vec<Uuid> = people.iter().map(|_| Uuid::new_v4()).collect();
                let words = |id| {
                    let at = ids.iter().position(|other| *other == id).expect("listed");
                    people[at].words.join(" ")
                };
                let mut answers = Vec::new();
                for (database, reversed) in [(&first, false), (&second, true)] {
                    let tenant = tenant(database).await;
                    let mut searcher = reference(&people, &ids);
                    // Ledger IDs are primary keys, so each database has its own.
                    if reversed {
                        searcher.pool.reverse();
                    }
                    store(database, &tenant, &searcher, &words).await;
                    let query = query(&ask, &searcher);
                    let found = statement(database, &tenant, ask.text, &query, None).await;
                    let unfiltered = oracle::Query {
                        filters: oracle::Filters::default(),
                        ..query
                    };
                    let all = statement(database, &tenant, ask.text, &unfiltered, None).await;
                    for row in &found {
                        assert!(all.iter().any(|other| other.id == row.id));
                    }
                    answers.push(format!("{found:?}"));
                }
                assert_eq!(answers[0], answers[1]);
            });
            Ok(())
        })
        .expect("determinism");
}

/// A query vector along the first axis, and a candidate `ones` steps away from it: the more
/// steps, the farther.
fn step(ones: usize) -> Vec<f32> {
    let mut values = vec![0.0; DIMENSIONS];
    values[0] = 16.0;
    values[1..=ones].fill(1.0);
    values
}

/// Broadening a filter recomputes every rank over the new eligible pool, and a candidate pushed
/// past the cutoff of 200 leaves the result (ADR 0012 §4).
#[test]
fn a_broadened_filter_recomputes_the_ranks_and_the_cutoff() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let (_db, pool) = database().await;
        let tenant = tenant(&pool).await;
        // By distance: 0..100 without the chip, then 100..250 with it.
        let ids: Vec<Uuid> = (0..250).map(|_| Uuid::new_v4()).collect();
        let people: Vec<Person> = (0..ids.len())
            .map(|at| Person {
                pool: History::Granted,
                scoring: History::Granted,
                anonymized: false,
                erasure_scheduled: false,
                skills: if at < 100 { Vec::new() } else { vec!["go"] },
                months: 24,
                country: None,
                offset: None,
                words: vec!["engineer"],
                embedding: Some((0, true)),
                pay: None,
                contracts: Vec::new(),
            })
            .collect();
        let mut searcher = reference(&people, &ids);
        for (at, candidate) in searcher.pool.iter_mut().enumerate() {
            let profile = candidate.profile.as_mut().expect("a profile");
            profile.embedding.as_mut().expect("an embedding").vector = step(at);
        }
        store(&pool, &tenant, &searcher, &|_| "engineer".to_owned()).await;
        let ask = |skills: &[&str]| oracle::Query {
            now: now(),
            min_notice_versions: [MIN_VERSION; 2],
            filters: oracle::Filters {
                skill_keys: skills.iter().map(|&s| s.to_owned()).collect(),
                ..oracle::Filters::default()
            },
            has_text: false,
            vector: Some(oracle::Embedding {
                config_digest: DIGEST.to_owned(),
                vector: step(0),
            }),
        };

        for (skills, expected) in [(&["go"][..], &ids[100..]), (&[], &ids[..200])] {
            let query = ask(skills);
            let found = statement(&pool, &tenant, None, &query, None).await;

            assert_eq!(found, searcher.search(&query));
            let ranks: Vec<(Uuid, Option<u32>, i64)> = found
                .iter()
                .map(|f| (f.id, f.semantic_rank, f.k1))
                .collect();
            let wanted: Vec<(Uuid, Option<u32>, i64)> = expected
                .iter()
                .zip(1u32..)
                .map(|(&id, rank)| (id, Some(rank), 1_000_000_000 / (60 + i64::from(rank))))
                .collect();
            assert_eq!(ranks, wanted);
        }
    });
}
