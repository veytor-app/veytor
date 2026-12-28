//! The indexed form of the talent search (ADR 0012 sections 2 to 4): when it runs, what it
//! leaves behind, its repair, its scope, its plans and its recall.

mod talent_world;

use ats_core::country_packs::Purpose;
use ats_core::ids::CandidateId;
use ats_core::privacy::consents::ConsentAction;
use ats_core::talent::search::{
    Filters, QueryVector, Ranked, SearchQuery, explain, ranked, ranked_indexed,
};
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use jiff::SignedDuration;
use talent_world::seeded::{Generator, configuration};
use talent_world::{World, now, world};

/// A unit of `count` profiles with a ready index, and the generator that made them.
async fn indexed_pool(dimensions: usize, count: usize) -> (World, Generator) {
    let w = world().await;
    let mut generator = Generator::new(1, dimensions);
    w.seeded_pool(&mut generator, count).await;
    w.ready_index(u32::try_from(count / 2).expect("a limit"))
        .await;
    (w, generator)
}

fn query<'a>(w: &World, values: &'a [f32], digest: &'a str) -> SearchQuery<'a> {
    SearchQuery {
        business_unit_id: w.unit,
        now: now(),
        filters: Filters::default(),
        text: None,
        vector: Some(QueryVector {
            values,
            config_digest: digest,
        }),
        after: None,
        rows: 51,
        exact_only: false,
    }
}

async fn tx(w: &World) -> TenantTx {
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    testing::force_custom_plan(&mut tx).await;
    tx
}

async fn indexed(w: &World, query: &SearchQuery<'_>) -> Option<Ranked> {
    ranked_indexed(&mut tx(w).await, query)
        .await
        .expect("the indexed form")
}

async fn exact(w: &World, query: SearchQuery<'_>) -> Ranked {
    let query = SearchQuery {
        exact_only: true,
        ..query
    };
    ranked(&mut tx(w).await, &query)
        .await
        .expect("the exact form")
}

fn ids(result: &Ranked) -> Vec<CandidateId> {
    result
        .candidates
        .iter()
        .map(|c| c.key.candidate_id)
        .collect()
}

async fn execute(w: &World, sql: &str) {
    let mut tx = w.raw().await;
    sqlx::query(sql).execute(&mut *tx).await.expect("a change");
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn only_a_ready_index_of_the_query_scope_is_walked() {
    let (w, mut generator) = indexed_pool(768, 40).await;
    let vector = generator.vector();
    let digest = configuration().digest(768);
    assert!(indexed(&w, &query(&w, &vector, &digest)).await.is_some());

    for state in ["building", "dropping"] {
        execute(
            &w,
            &format!("UPDATE talent_hnsw_indexes SET state = '{state}'"),
        )
        .await;
        assert!(
            indexed(&w, &query(&w, &vector, &digest)).await.is_none(),
            "{state}"
        );
    }
    execute(&w, "UPDATE talent_hnsw_indexes SET state = 'ready'").await;

    let other_digest = "c".repeat(64);
    let found = indexed(&w, &query(&w, &vector, &other_digest)).await;
    assert!(found.is_none(), "another configuration");
    let longer = vec![0.5; 1024];
    let found = indexed(&w, &query(&w, &longer, &digest)).await;
    assert!(found.is_none(), "another dimension");
    let other_unit = testing::create_business_unit(&w.pool, w.org, "Acme Two").await;
    let elsewhere = SearchQuery {
        business_unit_id: other_unit,
        ..query(&w, &vector, &digest)
    };
    assert!(indexed(&w, &elsewhere).await.is_none(), "another unit");

    execute(&w, "DELETE FROM talent_hnsw_indexes").await;
    let found = indexed(&w, &query(&w, &vector, &digest)).await;
    assert!(found.is_none(), "no row");
}

#[tokio::test]
async fn the_settings_of_the_indexed_statement_end_with_it() {
    const SETTINGS: [&str; 4] = [
        "hnsw.ef_search",
        "hnsw.iterative_scan",
        "hnsw.max_scan_tuples",
        "enable_seqscan",
    ];
    let (w, mut generator) = indexed_pool(768, 40).await;
    let vector = generator.vector();
    let digest = configuration().digest(768);
    let mut tx = tx(&w).await;
    // Loads the extension, which gives its settings their defaults.
    let _ = testing::cosine_distance(&mut tx).await;
    let mut before = Vec::new();
    for name in SETTINGS {
        before.push(testing::current_setting(&mut tx, name).await);
    }
    ranked_indexed(&mut tx, &query(&w, &vector, &digest))
        .await
        .expect("the indexed form")
        .expect("a ready index");
    for (name, value) in SETTINGS.into_iter().zip(before) {
        assert_eq!(
            testing::current_setting(&mut tx, name).await,
            value,
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_short_indexed_branch_is_computed_again_exactly() {
    // A fifth of 300 profiles passes the filter: fewer than the branch holds.
    let (w, mut generator) = indexed_pool(768, 300).await;
    let vector = generator.vector();
    let digest = configuration().digest(768);
    let filtered = SearchQuery {
        filters: Filters {
            min_years: Some(3),
            ..Filters::default()
        },
        ..query(&w, &vector, &digest)
    };
    let short = indexed(&w, &filtered).await.expect("a ready index");
    assert!(short.semantic_matches < 200);

    let found = ranked(&mut tx(&w).await, &filtered).await.expect("search");
    let truth = exact(&w, filtered).await;
    assert!(found.repaired);
    assert_eq!(found.semantic_matches, 60);
    assert_eq!((found.total, ids(&found)), (truth.total, ids(&truth)));
}

#[tokio::test]
async fn vectors_of_another_scope_never_change_the_order() {
    let (w, mut generator) = indexed_pool(768, 300).await;
    let vector = generator.vector();
    let digest = configuration().digest(768);
    let before = indexed(&w, &query(&w, &vector, &digest))
        .await
        .expect("a ready index");

    let unit = testing::create_business_unit(&w.pool, w.org, "Acme Two").await;
    let second = World::attach(w.pool.clone(), w.org, unit, w.owner, w.at);
    second.seeded_pool(&mut generator, 100).await;
    let (other, other_unit) = testing::create_organization(&w.pool, "globex").await;
    let owner = testing::insert_user(
        &w.pool,
        other,
        "owner@globex.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let third = World::attach(w.pool.clone(), other, other_unit, owner, w.at);
    third.seeded_pool(&mut generator, 100).await;
    // Another configuration of this unit: a copy of each vector under another digest.
    execute(
        &w,
        &format!(
            "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id,
                 candidate_id, talent_profile_id, text_digest, model, dimensions, config_digest,
                 embedding, ai_scoring_grant_id, talent_pool_grant_id)
             SELECT organization_id, business_unit_id, candidate_id, talent_profile_id,
                 text_digest, 'other', dimensions, repeat('c', 64), embedding,
                 ai_scoring_grant_id, talent_pool_grant_id
             FROM talent_profile_embeddings WHERE business_unit_id = '{}'",
            w.unit.as_uuid()
        ),
    )
    .await;

    let after = indexed(&w, &query(&w, &vector, &digest))
        .await
        .expect("a ready index");
    assert_eq!(ids(&after), ids(&before));
    assert_eq!(after.total, before.total);
}

#[tokio::test]
async fn a_candidate_who_withdrew_or_expired_is_absent_at_once() {
    let (w, mut generator) = indexed_pool(768, 300).await;
    let vector = generator.vector();
    let digest = configuration().digest(768);
    let before = indexed(&w, &query(&w, &vector, &digest))
        .await
        .expect("a ready index");
    let withdrawn = ids(&before)[0];
    w.consent(withdrawn, Purpose::AiScoring, ConsentAction::Withdrawn)
        .await;

    let after = indexed(&w, &query(&w, &vector, &digest))
        .await
        .expect("a ready index");
    assert!(!ids(&after).contains(&withdrawn));
    assert_eq!(after.candidates[0].rank, 1);
    assert_eq!(after.candidates[0].key.candidate_id, ids(&before)[1]);

    // The talent pool grants of the seeded profiles end a day after they were made.
    let expired = SearchQuery {
        now: now() + SignedDuration::from_hours(25),
        ..query(&w, &vector, &digest)
    };
    let found = indexed(&w, &expired).await.expect("a ready index");
    assert_eq!((found.total, ids(&found)), (0, Vec::new()));
}

/// Every node of a plan.
fn nodes<'a>(plan: &'a serde_json::Value, found: &mut Vec<&'a serde_json::Value>) {
    found.push(plan);
    for child in plan["Plans"].as_array().into_iter().flatten() {
        nodes(child, found);
    }
}

async fn plan(w: &World, query: &SearchQuery<'_>) -> serde_json::Value {
    explain(&mut tx(w).await, query, "FORMAT JSON")
        .await
        .expect("a plan")
}

async fn scans_every_profile(w: &World, query: &SearchQuery<'_>) -> bool {
    let plan = plan(w, query).await;
    let mut found = Vec::new();
    nodes(&plan[0]["Plan"], &mut found);
    found
        .iter()
        .any(|node| node["Node Type"] == "Seq Scan" && node["Relation Name"] == "talent_profiles")
}

async fn plan_uses(w: &World, query: &SearchQuery<'_>, index: &str) -> bool {
    let plan = plan(w, query).await;
    let mut found = Vec::new();
    nodes(&plan[0]["Plan"], &mut found);
    found.iter().any(|node| {
        node["Index Name"]
            .as_str()
            .is_some_and(|name| name.starts_with(index))
    })
}

#[tokio::test]
async fn each_form_has_its_plan_above_the_exact_scan_limit() {
    let w = world().await;
    let mut generator = Generator::new(1, 768);
    w.seeded_pool(&mut generator, 20_001).await;
    w.ready_index(ats_core::talent::hnsw::EXACT_SCAN_LIMIT)
        .await;
    let vector = generator.vector();
    let digest = configuration().digest(768);
    let semantic = query(&w, &vector, &digest);
    assert!(plan_uses(&w, &semantic, "talent_hnsw_").await);
    let exact_only = SearchQuery {
        exact_only: true,
        ..semantic
    };
    assert!(!plan_uses(&w, &exact_only, "talent_hnsw_").await);

    // A small unit of the same table does not pay for the large one.
    let unit = testing::create_business_unit(&w.pool, w.org, "Acme Two").await;
    let small = World::attach(w.pool.clone(), w.org, unit, w.owner, w.at);
    small.seeded_pool(&mut generator, 300).await;
    execute(&w, "ANALYZE talent_profiles").await;
    let text = SearchQuery {
        business_unit_id: unit,
        text: Some(talent_world::seeded::WORDS),
        vector: None,
        ..semantic
    };
    assert!(!scans_every_profile(&w, &text).await);
}

/// Over 50 queries, at least 990 of the 1,000 candidates of the exact Top 20s are in the Top 20s
/// of the statement through the unit's index, with no repair. Candidates are counted, not whole
/// queries: the graph differs from build to build, and one missing candidate would fail a query.
/// At 768 dimensions the candidates found also stand in the exact order; at 3,072 only the set
/// counts, because the index orders in half precision.
async fn recall(dimensions: usize, profiles: usize, others: usize) {
    let w = world().await;
    let mut generator = Generator::new(2, dimensions);
    w.seeded_pool(&mut generator, profiles).await;
    for name in ["Acme Two", "Acme Three", "Acme Four"] {
        if others == 0 {
            break;
        }
        let unit = testing::create_business_unit(&w.pool, w.org, name).await;
        let other = World::attach(w.pool.clone(), w.org, unit, w.owner, w.at);
        other.seeded_pool(&mut generator, others / 3).await;
    }
    w.ready_index(u32::try_from(profiles / 2).expect("a limit"))
        .await;

    let (index, held): (String, f32) = sqlx::query_as(
        "SELECT relname::text, reltuples FROM pg_class WHERE relname LIKE 'talent\\_hnsw\\_%'
             AND relkind = 'i' AND relam = (SELECT oid FROM pg_am WHERE amname = 'hnsw')",
    )
    .fetch_one(&w.pool)
    .await
    .expect("the one dedicated index");
    let own = profiles as f32;
    assert!((held - own).abs() <= own / 100.0, "{held} rows");

    let digest = configuration().digest(dimensions);
    let mut recalled = 0;
    let mut missed = Vec::new();
    let mut reordered = Vec::new();
    for turn in 0..50 {
        let vector = generator.vector();
        let filtered = SearchQuery {
            filters: Filters {
                min_years: Some(3),
                ..Filters::default()
            },
            rows: 20,
            ..query(&w, &vector, &digest)
        };
        if turn == 0 {
            assert!(plan_uses(&w, &filtered, &index).await);
        }
        let found = indexed(&w, &filtered).await.expect("a ready index");
        assert_eq!(found.semantic_matches, 200);
        let truth = exact(&w, filtered).await;
        let (found, truth) = (ids(&found), ids(&truth));
        assert_eq!(truth.len(), 20);
        let both: Vec<_> = truth.iter().filter(|id| found.contains(id)).collect();
        recalled += both.len();
        if both.len() < truth.len() {
            missed.push((turn, truth.len() - both.len()));
        }
        let order = found.iter().filter(|id| truth.contains(id));
        if dimensions == 768 && !order.eq(both) {
            reordered.push(turn);
        }
    }
    println!("{dimensions}: {recalled} of 1000 candidates, missed (query, count) {missed:?}");
    assert!(
        recalled >= 990,
        "{recalled} of 1000 candidates, missed (query, count) {missed:?}"
    );
    assert!(reordered.is_empty(), "another order, queries {reordered:?}");
}

#[tokio::test]
async fn the_index_recalls_the_exact_top_20_at_768_dimensions() {
    recall(768, 10_000, 40_000).await;
}

#[tokio::test]
async fn the_index_recalls_the_exact_top_20_at_3072_dimensions() {
    recall(3072, 2_000, 0).await;
}
