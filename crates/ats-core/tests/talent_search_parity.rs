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
use ats_core::country_packs::{CountryCode, DistanceUnit, NoticeLocale, Purpose};
use ats_core::db;
use ats_core::geo::{FixturePostalGeocoder, LatLon};
use ats_core::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId, UserId};
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use ats_core::talent::page::{PageRequest, SearchFilter, TalentSearch};
use ats_core::talent::query_embedding::QueryEmbeddings;
use ats_core::talent::search::{Filters, PayCeiling, QueryVector, SearchQuery, ranked};
use ats_core::talent::settings::SearchSettings;
use ats_core::testing::{self, TestDatabase};
use ats_diff_oracle::talent_search as oracle;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const DIGEST: &str = "abababababababababababababababababababababababababababababababab";
const OTHER_DIGEST: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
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
    skills: Vec<&'static str>,
    months: i32,
    country: Option<&'static str>,
    /// Degrees from the centre.
    offset: Option<(i8, i8)>,
    words: Vec<&'static str>,
    /// Degrees from the query's direction, and whether under the search's configuration.
    angle: Option<(u8, bool)>,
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
    let consent = (history(), history(), prop::bool::weighted(0.04));
    let profile = (
        prop::sample::subsequence(vec!["go", "rust", "sql"], 0..=3),
        0i32..240,
        prop::option::of(prop::sample::select(vec!["BR", "US"])),
        prop::option::of((-3i8..=3, -3i8..=3)),
        words(),
        prop::option::weighted(0.8, (0u8..180, prop::bool::weighted(0.9))),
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
        skills: profile.0,
        months: profile.1,
        country: profile.2,
        offset: profile.3,
        words: profile.4,
        angle: profile.5,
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

fn vector(degrees: u8) -> Vec<f32> {
    let angle = f64::from(degrees).to_radians();
    #[allow(clippy::cast_possible_truncation)]
    let pair = vec![angle.cos() as f32, angle.sin() as f32];
    pair
}

/// The ledger rows of one purpose, and the grant the profile was built under.
fn ledger(
    history: History,
    unit: BusinessUnitId,
    candidate: Uuid,
    purpose: Purpose,
) -> (Vec<ConsentRecord>, Option<Uuid>) {
    let row = |action, version, expires_at: Option<Timestamp>, at| ConsentRecord {
        id: ConsentId::new(),
        business_unit_id: unit,
        candidate_id: CandidateId::from_uuid(candidate),
        purpose,
        action,
        notice: NoticeIdentity {
            pack: "generic".to_owned(),
            version,
            locale: NoticeLocale::EnUs,
            sha256: "a".repeat(64),
        },
        source: ConsentSource::Portal,
        evidence_message_id: None,
        // A talent pool grant always expires.
        expires_at: expires_at.or_else(|| {
            (action == ConsentAction::Granted && purpose == Purpose::TalentPool)
                .then(|| now() + SignedDuration::from_hours(24))
        }),
        occurred_at: at,
    };
    let granted = |at| row(ConsentAction::Granted, MIN_VERSION, None, at);
    let rows = match history {
        History::Never => Vec::new(),
        History::Granted => vec![granted(ago(60))],
        History::Withdrawn => vec![
            granted(ago(60)),
            row(ConsentAction::Withdrawn, MIN_VERSION, None, ago(30)),
        ],
        History::Regranted { .. } => vec![
            granted(ago(60)),
            row(ConsentAction::Withdrawn, MIN_VERSION, None, ago(30)),
            granted(ago(10)),
        ],
        History::ExpiredNotSwept => vec![row(
            ConsentAction::Granted,
            MIN_VERSION,
            Some(ago(1)),
            ago(60),
        )],
        History::BelowMinimum => vec![row(ConsentAction::Granted, MIN_VERSION - 1, None, ago(60))],
    };
    let built = match history {
        History::Regranted { stale: false } => rows.last(),
        _ => rows.first(),
    }
    .map(|row| row.id.as_uuid());
    (rows, built)
}

fn reference(
    people: &[Person],
    ids: &[Uuid],
    unit: BusinessUnitId,
) -> oracle::ReferenceInMemoryHybridSearcher {
    let pool = people
        .iter()
        .zip(ids)
        .map(|(person, &id)| {
            let (mut rows, pool_grant) = ledger(person.pool, unit, id, Purpose::TalentPool);
            let (scoring, scoring_grant) = ledger(person.scoring, unit, id, Purpose::AiScoring);
            rows.extend(scoring);
            oracle::Candidate {
                id,
                anonymized: person.anonymized,
                erasure_scheduled: false,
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
                        embedding: person.angle.map(|(degrees, current)| oracle::Embedding {
                            config_digest: if current { DIGEST } else { OTHER_DIGEST }.to_owned(),
                            vector: vector(degrees),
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
                "id": row.id.as_uuid(),
                "candidate": candidate.id,
                "purpose": row.purpose.as_str(),
                "action": row.action.as_str(),
                "version": row.notice.version,
                "expires_at": row.expires_at.map(micros),
                "occurred_at": micros(row.occurred_at),
            }));
        }
    }
    let rows = Value::Array(rows);
    let records = "jsonb_to_recordset($3) AS r(id uuid, document uuid, parse uuid, profile uuid,
        built bool, anonymized bool, pay bigint, currency text, period text, contracts text[],
        pool_grant uuid, scoring_grant uuid, words text, skills text[], months int,
        country text, latitude float8, longitude float8, digest text, vector text)";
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
         SELECT $1, $2, r.id, r.profile, sha256('x'), 'fake-embed', 2, r.digest,
             r.vector::vector, r.scoring_grant, r.pool_grant
         FROM RECORDS WHERE r.built AND r.vector IS NOT NULL",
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
            vector: vector(0),
        }),
    }
}

/// The whole result of the production statement.
async fn statement(
    pool: &PgPool,
    tenant: &Tenant,
    text: Option<&str>,
    query: &oracle::Query,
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
            },
            text,
            vector: query.vector.as_ref().map(|v| QueryVector {
                values: &v.vector,
                config_digest: &v.config_digest,
            }),
            after: None,
            rows: 200,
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
            semantic_rank: row.semantic.map(|s| s.rank),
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
                let mut searcher = reference(&people, &ids, tenant.unit);
                let words = |id| {
                    let at = ids.iter().position(|other| *other == id).expect("listed");
                    people[at].words.join(" ")
                };
                store(&pool, &tenant, &searcher, &words).await;
                if let Some(text) = ask.text {
                    text_scores(&pool, &tenant, text, &mut searcher).await;
                }
                let query = query(&ask, &searcher);

                let found = statement(&pool, &tenant, ask.text, &query).await;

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
                    let mut searcher = reference(&people, &ids, tenant.unit);
                    // Ledger IDs are primary keys, so each database has its own.
                    if reversed {
                        searcher.pool.reverse();
                    }
                    store(database, &tenant, &searcher, &words).await;
                    let query = query(&ask, &searcher);
                    let found = statement(database, &tenant, ask.text, &query).await;
                    let unfiltered = oracle::Query {
                        filters: oracle::Filters::default(),
                        ..query
                    };
                    let all = statement(database, &tenant, ask.text, &unfiltered).await;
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
