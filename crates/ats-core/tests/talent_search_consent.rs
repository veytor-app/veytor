//! Consent after ranking (ADR 0012 sections 3 and 5): each order ranks its rows and then checks
//! both stored grants until its limit is full.

mod talent_world;

use std::collections::HashSet;

use ats_core::ids::CandidateId;
use ats_core::talent::search::{Filters, QueryVector, Ranked, SearchQuery, explain, ranked};
use ats_core::testing;
use talent_world::seeded::{Generator, WORDS, configuration};
use talent_world::{World, now, world};
use uuid::Uuid;

fn query<'a>(w: &World) -> SearchQuery<'a> {
    SearchQuery {
        business_unit_id: w.unit,
        now: now(),
        filters: Filters::default(),
        text: None,
        vector: None,
        after: None,
        rows: 200,
        exact_only: false,
    }
}

async fn search(w: &World, query: &SearchQuery<'_>) -> Ranked {
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    testing::force_custom_plan(&mut tx).await;
    ranked(&mut tx, query).await.expect("search")
}

fn ids(result: &Ranked) -> HashSet<Uuid> {
    result
        .candidates
        .iter()
        .map(|c| c.key.candidate_id.as_uuid())
        .collect()
}

async fn execute(w: &World, sql: &str, candidates: &[Uuid]) {
    let mut tx = w.raw().await;
    sqlx::query(sql)
        .bind(candidates)
        .execute(&mut *tx)
        .await
        .expect("a change");
    tx.commit().await.expect("commit");
}

/// A later ledger row of one purpose for each candidate: a copy of their grant.
fn later_row(action: &str, expires: &str) -> String {
    format!(
        "INSERT INTO privacy_consents
         SELECT (jsonb_populate_record(g, jsonb_build_object('id', gen_random_uuid(),
             'action', '{action}', 'expires_at', {expires},
             'occurred_at', g.occurred_at + interval '1 second'))).*
         FROM privacy_consents g
         WHERE g.purpose = 'ai_scoring' AND g.candidate_id = ANY($1)"
    )
}

#[tokio::test]
async fn ineligible_rows_that_rank_first_take_no_place_of_a_branch() {
    let w = world().await;
    let mut generator = Generator::new(3, 768);
    w.seeded_pool(&mut generator, 420).await;
    let vector = generator.vector();
    // 210 profiles rank first in all three orders, and then withdraw.
    let mut tx = w.raw().await;
    let first: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE talent_profiles SET experience_months = 240,
             search_document = to_tsvector('english', 'engineer engineer engineer')
         WHERE candidate_id IN (SELECT candidate_id FROM talent_profile_embeddings
                                ORDER BY candidate_id LIMIT 210)
         RETURNING candidate_id",
    )
    .fetch_all(&mut *tx)
    .await
    .expect("the leaders");
    sqlx::query(
        "UPDATE talent_profile_embeddings SET embedding = $2::vector
         WHERE candidate_id = ANY($1)",
    )
    .bind(&first)
    .bind(serde_json::to_string(&vector).expect("a vector"))
    .execute(&mut *tx)
    .await
    .expect("their vectors");
    tx.commit().await.expect("commit");
    execute(&w, &later_row("withdrawn", "NULL"), &first).await;
    let first: HashSet<Uuid> = first.into_iter().collect();

    let digest = configuration().digest(768);
    let semantic = SearchQuery {
        vector: Some(QueryVector {
            values: &vector,
            config_digest: &digest,
        }),
        ..query(&w)
    };
    let text = SearchQuery {
        text: Some(WORDS),
        ..query(&w)
    };
    for (label, asked, sizes) in [
        ("semantic", semantic, (200, 0)),
        ("text", text, (0, 200)),
        ("filters only", query(&w), (0, 0)),
    ] {
        let found = search(&w, &asked).await;
        assert_eq!(
            (found.semantic_matches, found.text_matches),
            sizes,
            "{label}"
        );
        assert_eq!(found.total, 200, "{label}");
        assert!(ids(&found).is_disjoint(&first), "{label}");
        let ranks: Vec<u32> = found.candidates.iter().map(|c| c.rank).collect();
        assert_eq!(ranks, (1..=200).collect::<Vec<_>>(), "{label}");
    }
}

#[tokio::test]
async fn a_profile_whose_grant_was_replaced_is_absent() {
    let w = world().await;
    let kept = w.profile(talent_world::Profile::default()).await;
    let replaced = w.profile(talent_world::Profile::default()).await;
    execute(
        &w,
        &later_row("granted", "g.expires_at"),
        &[replaced.as_uuid()],
    )
    .await;

    let found = search(&w, &query(&w)).await;
    let listed: Vec<CandidateId> = found
        .candidates
        .iter()
        .map(|c| c.key.candidate_id)
        .collect();
    assert_eq!((found.total, listed), (1, vec![kept]));
}

/// The rows each consent check of a plan read.
fn checked(plan: &serde_json::Value, found: &mut Vec<f64>) {
    let filters_consent = plan["Filter"]
        .as_str()
        .is_some_and(|filter| filter.contains("talvoro_consent_active"));
    if filters_consent {
        let count = |name: &str| plan[name].as_f64().unwrap_or(0.0);
        found
            .push((count("Actual Rows") + count("Rows Removed by Filter")) * count("Actual Loops"));
    }
    for child in plan["Plans"].as_array().into_iter().flatten() {
        checked(child, found);
    }
}

#[tokio::test]
async fn each_branch_checks_the_consent_of_the_rows_it_keeps_and_not_of_the_pool() {
    let w = world().await;
    let mut generator = Generator::new(4, 768);
    w.seeded_pool(&mut generator, 3_000).await;
    sqlx::query("ANALYZE")
        .execute(&w.pool)
        .await
        .expect("statistics");
    let vector = generator.vector();
    let digest = configuration().digest(768);
    let both = SearchQuery {
        text: Some(WORDS),
        vector: Some(QueryVector {
            values: &vector,
            config_digest: &digest,
        }),
        ..query(&w)
    };
    for (label, asked, branches) in [("two branches", both, 2), ("filters only", query(&w), 1)] {
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        testing::force_custom_plan(&mut tx).await;
        let plan = explain(&mut tx, &asked, "ANALYZE, FORMAT JSON")
            .await
            .expect("a plan");
        let mut rows = Vec::new();
        checked(&plan[0]["Plan"], &mut rows);
        // A branch the query does not have reads no row.
        rows.retain(|read| *read > 0.0);
        assert_eq!(rows, vec![200.0; branches], "{label}");
    }
}
