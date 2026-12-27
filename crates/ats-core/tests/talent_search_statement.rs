//! The ranked statement of the talent search (spec §§6.3 and 6.5; ADR 0012 section 3).

mod talent_world;

use ats_core::country_packs::Purpose;
use ats_core::geo::LatLon;
use ats_core::ids::CandidateId;
use ats_core::privacy::consents::ConsentAction;
use ats_core::talent::search::{
    Filters, PayCeiling, QueryVector, Ranked, SearchQuery, SortKey, ranked,
};
use ats_core::testing;
use jiff::SignedDuration;
use talent_world::{DIGEST, Profile, World, now, world};

impl World {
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
            exact_only: false,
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

/// Every row of the result, read one page of one row at a time through its sort key.
async fn paged(w: &World, query: SearchQuery<'_>) -> Vec<(CandidateId, i64, i64)> {
    let mut after = None;
    let mut seen = Vec::new();
    loop {
        let result = w
            .search(SearchQuery {
                after,
                rows: 1,
                ..query
            })
            .await;
        let Some(row) = result.candidates.first() else {
            return seen;
        };
        assert_eq!(row.rank as usize, seen.len() + 1);
        seen.push((row.key.candidate_id, row.key.k1, row.key.k2));
        after = Some(row.key);
    }
}

fn fused<'a>(w: &World) -> SearchQuery<'a> {
    SearchQuery {
        text: Some("rust"),
        vector: Some(QueryVector {
            values: &[1.0, 0.0],
            config_digest: DIGEST,
        }),
        ..w.query()
    }
}

#[tokio::test]
async fn a_tied_score_and_best_rank_page_by_candidate() {
    let w = world().await;
    // First of one branch each: the same score and the same best rank.
    let near = w
        .profile(Profile {
            words: "gardener",
            vector: Some([1.0, 0.0]),
            ..Profile::default()
        })
        .await;
    let worded = w
        .profile(Profile {
            words: "rust",
            ..Profile::default()
        })
        .await;
    let mut expected = [near, worded];
    expected.sort_by_key(|id| id.as_uuid());

    let seen = paged(&w, fused(&w)).await;

    let score = 1_000_000_000 / 61;
    assert_eq!(seen, [(expected[0], score, 1), (expected[1], score, 1)]);
}

#[tokio::test]
async fn a_tied_score_pages_by_the_best_branch_rank() {
    let w = world().await;
    // First by meaning alone, and 62nd of both branches: 1/61 = 2 * 1/122 in integers.
    let first_of_one = w
        .profile(Profile {
            words: "gardener",
            vector: Some([1.0, 0.0]),
            ..Profile::default()
        })
        .await;
    for filler in 0..61 {
        w.profile(Profile {
            words: "rust rust rust",
            vector: (filler < 60).then_some([1.0, 1.0]),
            ..Profile::default()
        })
        .await;
    }
    let both = w
        .profile(Profile {
            words: "rust",
            vector: Some([0.0, 1.0]),
            ..Profile::default()
        })
        .await;

    let seen = paged(&w, fused(&w)).await;

    assert_eq!(seen.len(), 63);
    let score = 1_000_000_000 / 61;
    let at = |id| seen.iter().position(|row| row.0 == id).expect("ranked");
    assert_eq!(seen[at(first_of_one)], (first_of_one, score, 1));
    assert_eq!(seen[at(both)], (both, score, 62));
    assert!(at(first_of_one) < at(both));
}
