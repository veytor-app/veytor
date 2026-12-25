//! The ranked statement of the talent search (spec §§6.3 and 6.5; ADR 0012 section 3).

use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::geo::LatLon;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::talent::search::{
    Filters, PayCeiling, QueryVector, Ranked, SearchQuery, SortKey, ranked,
};
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const DIGEST: &str = "abababababababababababababababababababababababababababababababab";

fn now() -> Timestamp {
    "2026-07-28T10:00:00Z".parse().expect("a timestamp")
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
}

/// One profile to store.
struct Profile {
    words: &'static str,
    months: i32,
    skill_keys: &'static [&'static str],
    vector: Option<[f32; 2]>,
    country: Option<&'static str>,
    point: Option<(f64, f64)>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            words: "engineer",
            months: 24,
            skill_keys: &[],
            vector: None,
            country: None,
            point: None,
        }
    }
}

async fn world() -> World {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    World {
        _db: test_db,
        pool,
        org,
        unit,
        owner,
    }
}

impl World {
    async fn raw(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .expect("system access");
        tx
    }

    async fn consent(
        &self,
        candidate: CandidateId,
        purpose: Purpose,
        action: ConsentAction,
    ) -> Uuid {
        append_consent(
            &self.pool,
            self.org,
            self.unit,
            candidate,
            purpose,
            action,
            1,
            (purpose == Purpose::TalentPool).then(|| now() + SignedDuration::from_hours(24)),
            now()
                - SignedDuration::try_from(Duration::from_secs(
                    if action == ConsentAction::Granted {
                        60
                    } else {
                        30
                    },
                ))
                .expect("a duration"),
        )
        .await
        .id
        .as_uuid()
    }

    /// A candidate in the talent pool with a profile.
    async fn profile(&self, profile: Profile) -> CandidateId {
        let email = format!("{}@acme.test", Uuid::new_v4().simple());
        let candidate = testing::insert_candidate(
            &self.pool,
            self.org,
            self.unit,
            self.owner,
            "Ana Souza",
            &email,
            now(),
        )
        .await;
        let scoring = self
            .consent(candidate, Purpose::AiScoring, ConsentAction::Granted)
            .await;
        let pool_grant = self
            .consent(candidate, Purpose::TalentPool, ConsentAction::Granted)
            .await;
        let (document, parse, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = self.raw().await;
        sqlx::query(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, created_at,
                 channel)
             VALUES ($1, $2, $3, $4, 'resume', 'key/' || $1::uuid, 'pdf', 10, repeat('a', 64),
                 now(), 'staff_upload')",
        )
        .bind(document)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(&mut *tx)
        .await
        .expect("a document");
        sqlx::query(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text, source_text_sha256,
                 parsed_profile_json, consent_grant_id, received_on, created_at)
             VALUES ($1, $2, $3, $4, $5, 'succeeded', 'pdf_text', 'rp1', 'text',
                 sha256('text'), '{}'::jsonb, $6, '2026-07-01', now())",
        )
        .bind(parse)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(document)
        .bind(scoring)
        .execute(&mut *tx)
        .await
        .expect("a parse");
        sqlx::query(
            "INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
                 resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config,
                 search_document, skill_keys, experience_months, country_code, latitude,
                 longitude, location_source, index_version, built_from_digest, refreshed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'english', to_tsvector('english', $8), $9, $10,
                 $11, $12, $13, CASE WHEN $12::float8 IS NOT NULL THEN 'candidate' END, 1,
                 sha256('x'), now())",
        )
        .bind(id)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(parse)
        .bind(scoring)
        .bind(pool_grant)
        .bind(profile.words)
        .bind(profile.skill_keys)
        .bind(profile.months)
        .bind(profile.country)
        .bind(profile.point.map(|p| p.0))
        .bind(profile.point.map(|p| p.1))
        .execute(&mut *tx)
        .await
        .expect("a profile");
        if let Some(vector) = profile.vector {
            sqlx::query(
                "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id,
                     candidate_id, talent_profile_id, text_digest, model, dimensions,
                     config_digest, embedding, ai_scoring_grant_id, talent_pool_grant_id)
                 VALUES ($1, $2, $3, $4, sha256('x'), 'fake-embed', 2, $5, $6::vector, $7, $8)",
            )
            .bind(self.org.as_uuid())
            .bind(self.unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(id)
            .bind(DIGEST)
            .bind(format!("[{},{}]", vector[0], vector[1]))
            .bind(scoring)
            .bind(pool_grant)
            .execute(&mut *tx)
            .await
            .expect("an embedding");
        }
        tx.commit().await.expect("commit");
        candidate
    }

    async fn search(&self, query: SearchQuery<'_>) -> Ranked {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        ranked(&mut tx, &query).await.expect("search")
    }

    fn query(&self) -> SearchQuery<'static> {
        SearchQuery {
            business_unit_id: self.unit,
            now: now(),
            filters: Filters::default(),
            text: None,
            vector: None,
            after: None,
            rows: 50,
        }
    }
}

fn ids(result: &Ranked) -> Vec<CandidateId> {
    result
        .candidates
        .iter()
        .map(|c| c.key.candidate_id)
        .collect()
}

#[tokio::test]
async fn both_branches_are_fused_in_integers_and_the_best_rank_breaks_a_tie() {
    let w = world().await;
    let near_only = w
        .profile(Profile {
            words: "gardener",
            vector: Some([1.0, 0.0]),
            ..Profile::default()
        })
        .await;
    let both = w
        .profile(Profile {
            words: "rust engineer",
            vector: Some([1.0, 1.0]),
            ..Profile::default()
        })
        .await;
    w.profile(Profile {
        words: "gardener",
        ..Profile::default()
    })
    .await;
    let result = w
        .search(SearchQuery {
            text: Some("rust"),
            vector: Some(QueryVector {
                values: &[1.0, 0.0],
                config_digest: DIGEST,
            }),
            ..w.query()
        })
        .await;
    assert_eq!(ids(&result), [both, near_only]);
    assert_eq!(
        (result.semantic_matches, result.text_matches, result.total),
        (2, 1, 2)
    );
    let first = &result.candidates[0];
    assert_eq!(first.key.k1, 1_000_000_000 / 62 + 1_000_000_000 / 61);
    assert_eq!((first.key.k2, first.text_rank, first.rank), (1, Some(1), 1));
    let second = &result.candidates[1];
    assert_eq!(
        (second.key.k1, second.text_rank),
        (1_000_000_000 / 61, None)
    );
    let semantic = second.semantic.as_ref().expect("a semantic match");
    assert_eq!((semantic.rank, semantic.distance), (1, 0.0));
}

#[tokio::test]
async fn a_vector_of_another_configuration_is_not_compared() {
    let w = world().await;
    w.profile(Profile {
        vector: Some([1.0, 0.0]),
        ..Profile::default()
    })
    .await;
    let other = "c".repeat(64);
    let result = w
        .search(SearchQuery {
            vector: Some(QueryVector {
                values: &[1.0, 0.0],
                config_digest: &other,
            }),
            ..w.query()
        })
        .await;
    assert_eq!((result.total, ids(&result)), (0, vec![]));
}

#[tokio::test]
async fn without_a_branch_experience_orders_and_the_key_pages_the_result() {
    let w = world().await;
    let mut expected = Vec::new();
    for months in [60, 36, 36, 12] {
        expected.push((
            -months,
            w.profile(Profile {
                months,
                ..Profile::default()
            })
            .await,
        ));
    }
    expected.sort_by_key(|(months, id)| (*months, id.as_uuid()));
    let expected: Vec<_> = expected.into_iter().map(|(_, id)| id).collect();
    let mut after: Option<SortKey> = None;
    let mut seen = Vec::new();
    loop {
        let result = w
            .search(SearchQuery {
                after,
                rows: 1,
                ..w.query()
            })
            .await;
        assert_eq!(result.total, 4);
        let Some(row) = result.candidates.first() else {
            break;
        };
        assert_eq!(row.rank as usize, seen.len() + 1);
        seen.push(row.key.candidate_id);
        after = Some(row.key);
    }
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn only_a_candidate_with_both_consents_in_force_is_ranked_or_counted() {
    let w = world().await;
    let kept = w.profile(Profile::default()).await;
    for purpose in [Purpose::AiScoring, Purpose::TalentPool] {
        let withdrawn = w.profile(Profile::default()).await;
        w.consent(withdrawn, purpose, ConsentAction::Withdrawn)
            .await;
    }
    let result = w.search(w.query()).await;
    assert_eq!((result.total, ids(&result)), (1, vec![kept]));
    let expired = w
        .search(SearchQuery {
            now: now() + SignedDuration::from_hours(25),
            ..w.query()
        })
        .await;
    assert_eq!(expired.total, 0);
}

#[tokio::test]
async fn another_organization_finds_nothing_of_this_one() {
    let w = world().await;
    w.profile(Profile::default()).await;
    let (other, _) = testing::create_organization(&w.pool, "globex").await;
    let mut tx = testing::tenant_tx(&w.pool, other).await;
    let result = ranked(&mut tx, &w.query()).await.expect("search");
    assert_eq!(result.total, 0);
}

#[tokio::test]
async fn every_filter_applies_and_an_unstated_preference_passes() {
    let w = world().await;
    let fits = w
        .profile(Profile {
            months: 36,
            skill_keys: &["rust", "sql"],
            country: Some("BR"),
            point: Some((-23.55, -46.63)),
            ..Profile::default()
        })
        .await;
    let bare = w
        .profile(Profile {
            months: 12,
            ..Profile::default()
        })
        .await;
    let chips = ["rust".to_owned(), "sql".to_owned()];
    let contracts = ["clt".to_owned()];
    let base = Filters::default();
    let centre = LatLon {
        latitude: -23.55,
        longitude: -46.63,
    };
    let far = LatLon {
        latitude: -22.9,
        longitude: -43.2,
    };
    let pay = PayCeiling {
        max_cents: 100,
        currency: "BRL",
        periods_per_year: 12,
    };
    for (filters, expected) in [
        (
            Filters {
                skill_keys: &chips,
                ..base
            },
            vec![fits],
        ),
        (
            Filters {
                min_years: Some(3),
                ..base
            },
            vec![fits],
        ),
        (
            Filters {
                max_years: Some(1),
                ..base
            },
            vec![bare],
        ),
        (
            Filters {
                country_code: Some("BR"),
                ..base
            },
            vec![fits],
        ),
        (
            Filters {
                within: Some((centre, 1.0)),
                ..base
            },
            vec![fits],
        ),
        (
            Filters {
                within: Some((far, 100.0)),
                ..base
            },
            vec![],
        ),
        (
            Filters {
                pay: Some(pay),
                ..base
            },
            vec![fits, bare],
        ),
        (
            Filters {
                contract_types: &contracts,
                ..base
            },
            vec![fits, bare],
        ),
    ] {
        let result = w
            .search(SearchQuery {
                filters,
                ..w.query()
            })
            .await;
        assert_eq!(ids(&result), expected, "{filters:?}");
    }
    // A stated pay above the ceiling, in another currency, or another contract type, hides.
    for (cents, currency, period, visible) in [
        (100_i64, "BRL", "month", true),
        (101, "BRL", "month", false),
        (1200, "BRL", "year", true),
        (1, "USD", "month", false),
    ] {
        let mut tx = w.raw().await;
        sqlx::query(
            "UPDATE candidates SET desired_pay_min_cents = $2, desired_pay_currency = $3,
                 desired_pay_period = $4, desired_contract_types = '{pj}' WHERE id = $1",
        )
        .bind(fits.as_uuid())
        .bind(cents)
        .bind(currency)
        .bind(period)
        .execute(&mut *tx)
        .await
        .expect("preferences");
        tx.commit().await.expect("commit");
        let filters = Filters {
            pay: Some(pay),
            ..base
        };
        let result = w
            .search(SearchQuery {
                filters,
                ..w.query()
            })
            .await;
        assert_eq!(
            ids(&result).contains(&fits),
            visible,
            "{cents} {currency} {period}"
        );
    }
    let filters = Filters {
        contract_types: &contracts,
        ..base
    };
    let result = w
        .search(SearchQuery {
            filters,
            ..w.query()
        })
        .await;
    assert_eq!(ids(&result), [bare]);
}
