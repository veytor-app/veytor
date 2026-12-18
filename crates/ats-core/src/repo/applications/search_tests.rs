//! The search and filter statements against PostgreSQL: paging, counts, and plans.
//!
//! Plans are captured from the production statements through the tenant transaction, so row-level
//! security applies as it does in production, with `ANALYZE` run after the seed.

use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use super::*;
use crate::db;
use crate::pipeline::stages;
use crate::testing::{self, TestDatabase};

fn plan_nodes(plan: &Value) -> Vec<&Value> {
    let mut nodes = vec![plan];
    if let Some(children) = plan["Plans"].as_array() {
        for child in children {
            nodes.extend(plan_nodes(child));
        }
    }
    nodes
}

fn has_seq_scan_on(nodes: &[&Value], relation: &str) -> bool {
    nodes
        .iter()
        .any(|node| node["Node Type"] == "Seq Scan" && node["Relation Name"] == relation)
}

fn index_node<'a>(nodes: &[&'a Value], index: &str) -> Option<&'a Value> {
    nodes
        .iter()
        .copied()
        .find(|node| node["Index Name"] == index)
}

/// Candidate names the model knows the matches of: (name, [(term, matches)]).
const PEOPLE: [&str; 6] = [
    "José Alvarez",
    "JOSÉ Lima",
    "Ana Lima",
    "Maria Alvarez",
    "Jose\u{301} Costa",
    "Zoe Nobody",
];
const TERMS: [(&str, [bool; 6]); 5] = [
    ("jose", [true, true, false, false, true, false]),
    ("lim", [false, true, true, false, false, false]),
    ("alvarez", [true, false, false, true, false, false]),
    ("JOSÉ", [true, true, false, false, true, false]),
    ("zzz", [false; 6]),
];

#[test]
fn paging_under_filters_returns_every_match_exactly_once() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_database, pool, org, unit, job, stage) = runtime.block_on(async {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "pipeline-search-model").await;
        let job = JobId::from_uuid(testing::pipeline::insert_job(&pool, org, unit).await);
        let mut tx = testing::tenant_tx(&pool, org).await;
        let stage = stages::create(&mut tx, unit, job, "Screening", None, Timestamp::UNIX_EPOCH)
            .await
            .unwrap()
            .id;
        tx.commit().await.unwrap();
        (database, pool, org, unit, job, stage)
    });

    // One row of the model: (seconds in stage, person, requested, submitted).
    let row = (0_i64..8, 0..PEOPLE.len(), 0_i16..3, 0_i16..3);
    let cases = (
        prop::collection::vec(row, 1..=40),
        1_u16..=9,
        prop::option::of(0..TERMS.len()),
        prop::option::of(0_i64..9),
        prop::option::of(0_i64..9),
        prop::option::of(0_u8..3),
    );
    TestRunner::new(Config::with_cases(40))
        .run(&cases, |(rows, limit, term, after, before, status)| {
            runtime.block_on(async {
                let mut tx = testing::tenant_tx(&pool, org).await;
                let mut model: Vec<(i64, Uuid, usize, i16, i16)> = rows
                    .into_iter()
                    .map(|(seconds, person, requested, submitted)| {
                        (seconds, Uuid::new_v4(), person, requested, submitted)
                    })
                    .collect();
                sqlx::query("
                    WITH people AS (
                        INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email,
                                                created_by, last_activity_at, retention_until, created_at)
                        SELECT input.id, $1, $2, input.name, input.id || '@example.com',
                               jsonb_build_object('kind','user','id',$7::uuid), now(), now(), now()
                        FROM unnest($5::uuid[], $6::text[]) AS input(id, name)
                        RETURNING id, created_by
                    )
                    INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id,
                                              current_stage_id, stage_entered_at, source, created_by,
                                              created_at, updated_at, scorecards_requested, scorecards_submitted)
                    SELECT p.id, $1, $2, $3, p.id, $4, to_timestamp(input.seconds::float8), 'staff',
                           p.created_by, now(), now(), input.requested, input.submitted
                    FROM unnest($5::uuid[], $8::bigint[], $9::smallint[], $10::smallint[])
                         AS input(id, seconds, requested, submitted)
                    JOIN people p USING (id)
                ")
                .bind(org.as_uuid()).bind(unit.as_uuid()).bind(job.as_uuid()).bind(stage)
                .bind(model.iter().map(|row| row.1).collect::<Vec<_>>())
                .bind(model.iter().map(|row| PEOPLE[row.2].to_owned()).collect::<Vec<_>>())
                .bind(Uuid::nil())
                .bind(model.iter().map(|row| row.0).collect::<Vec<_>>())
                .bind(model.iter().map(|row| row.3).collect::<Vec<_>>())
                .bind(model.iter().map(|row| row.4).collect::<Vec<_>>())
                .execute(tx.conn()).await.unwrap();

                let status = status.map(|status| match status {
                    0 => ScorecardStatus::Pending,
                    1 => ScorecardStatus::Complete,
                    _ => ScorecardStatus::None,
                });
                let filters = SearchFilters {
                    q: term.map(|term| TERMS[term].0.to_owned()),
                    entered_after: after.map(|seconds| Timestamp::from_second(seconds).unwrap()),
                    entered_before: before.map(|seconds| Timestamp::from_second(seconds).unwrap()),
                    scorecards: status,
                };
                let wanted = |&(seconds, _, person, requested, submitted): &(i64, Uuid, usize, i16, i16)| {
                    term.is_none_or(|term| TERMS[term].1[person])
                        && after.is_none_or(|after| seconds >= after)
                        && before.is_none_or(|before| seconds < before)
                        && status.is_none_or(|status| match status {
                            ScorecardStatus::Pending => requested > 0,
                            ScorecardStatus::Complete => requested == 0 && submitted > 0,
                            ScorecardStatus::None => requested == 0 && submitted == 0,
                        })
                };
                let mut expected: Vec<_> = model
                    .iter()
                    .filter(|row| wanted(row))
                    .map(|row| (row.0, row.1))
                    .collect();
                expected.sort_unstable();
                model.sort_unstable();

                let mut observed = Vec::new();
                let mut cursor = None;
                loop {
                    let Searched::Found(Some(mut cards)) = column_page_filtered(
                        &mut tx, unit, job, stage, cursor, limit + 1, &filters,
                    )
                    .await
                    .unwrap() else {
                        panic!("the column exists and the term is usable");
                    };
                    let more = cards.len() > usize::from(limit);
                    cards.truncate(usize::from(limit));
                    observed.extend(cards.iter().map(|card| (card.stage_entered_at / 1_000_000, card.id)));
                    prop_assert!(observed.len() <= expected.len());
                    if !more {
                        break;
                    }
                    cursor = Cursor::decode(&cards.last().unwrap().cursor());
                    prop_assert!(cursor.is_some());
                }
                prop_assert_eq!(&observed, &expected);

                // The board's matched count and first page agree with the same model.
                let Searched::Found(columns) =
                    board_filtered(&mut tx, unit, job, limit + 1, &filters).await.unwrap()
                else {
                    panic!("the term is usable");
                };
                let column = columns
                    .iter()
                    .find(|column| column.stage.as_ref().is_some_and(|s| s.id == stage))
                    .unwrap();
                prop_assert_eq!(column.matched_count, Some(i64::try_from(expected.len()).unwrap()));
                prop_assert_eq!(column.application_count, i64::try_from(model.len()).unwrap());
                let first: Vec<_> = column.cards.iter().take(usize::from(limit)).map(|card| (card.stage_entered_at / 1_000_000, card.id)).collect();
                prop_assert_eq!(&first[..], &expected[..expected.len().min(usize::from(limit))]);
                drop(tx);
                Ok(())
            })
        })
        .unwrap();
    runtime.block_on(pool.close());
}

const AT: &str = "2026-01-01T00:00:00Z";
const VOLUME: i64 = 20_000;

/// One job with 20,000 applications in one stage, a rare name, and scorecard counters on 1% of
/// the cards for each partial index, after `ANALYZE`.
async fn seed_volume(
    pool: &sqlx::PgPool,
    org: crate::ids::OrganizationId,
    unit: BusinessUnitId,
) -> (JobId, Uuid) {
    let job = JobId::from_uuid(testing::pipeline::insert_job(pool, org, unit).await);
    let mut tx = testing::tenant_tx(pool, org).await;
    let stage = stages::create(&mut tx, unit, job, "Review", None, AT.parse().unwrap())
        .await
        .unwrap()
        .id;
    sqlx::query("
        WITH people AS (
            INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, created_by,
                                    last_activity_at, retention_until, created_at)
            SELECT gen_random_uuid(), $1, $2,
                   CASE WHEN n = 1 THEN 'Search Needle' ELSE 'Candidate ' || n END,
                   'candidate-' || n || '@example.com',
                   jsonb_build_object('kind', 'user', 'id', $5::uuid),
                   $6::text::timestamptz, $6::text::timestamptz + interval '1 year', $6::text::timestamptz
            FROM generate_series(1, $7) AS n
            RETURNING id, created_by, created_at, email
        )
        INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id,
                                  current_stage_id, stage_entered_at, source, created_by, created_at,
                                  updated_at, scorecards_requested, scorecards_submitted)
        SELECT gen_random_uuid(), $1, $2, $3, id, $4,
               created_at + make_interval(secs => n),
               'staff', created_by, created_at, created_at,
               CASE WHEN n % 100 = 0 THEN 1 ELSE 0 END,
               CASE WHEN n % 100 = 1 THEN 1 ELSE 0 END
        FROM (SELECT id, created_by, created_at, split_part(split_part(email, '@', 1), '-', 2)::integer AS n
              FROM people) p
    ")
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .bind(stage)
    .bind(Uuid::nil())
    .bind(AT)
    .bind(VOLUME as i32)
    .execute(tx.conn())
    .await
    .unwrap();
    tx.commit().await.unwrap();
    for table in ["applications", "candidates"] {
        sqlx::query(&format!("VACUUM (ANALYZE) {table}"))
            .execute(pool)
            .await
            .unwrap();
    }
    (job, stage)
}

#[allow(clippy::too_many_arguments)]
async fn explain_column(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
    cursor: Option<(i64, Uuid)>,
    filters: &SearchFilters,
) -> Value {
    let sql = format!("EXPLAIN (ANALYZE, FORMAT JSON) {COLUMN_FILTERED_SQL}");
    sqlx::query_scalar(&sql)
        .persistent(false)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .bind(8_i64)
        .bind(cursor.map(|cursor| cursor.0))
        .bind(cursor.map(|cursor| cursor.1))
        .bind(filters.q.as_deref())
        .bind(filters.entered_after.map(micros))
        .bind(filters.entered_before.map(micros))
        .bind(filters.scorecards.map(|status| status.as_str()))
        .fetch_one(tx.conn())
        .await
        .unwrap()
}

async fn explain_board(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    filters: &SearchFilters,
) -> Value {
    let sql = format!("EXPLAIN (ANALYZE, FORMAT JSON) {BOARD_FILTERED_SQL}");
    sqlx::query_scalar(&sql)
        .persistent(false)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(8_i64)
        .bind(filters.q.as_deref())
        .bind(filters.entered_after.map(micros))
        .bind(filters.entered_before.map(micros))
        .bind(filters.scorecards.map(|status| status.as_str()))
        .fetch_one(tx.conn())
        .await
        .unwrap()
}

#[tokio::test]
async fn filtered_reads_use_the_board_and_partial_indexes_without_a_sequential_scan() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "pipeline-search-plans").await;
    let (job, stage) = seed_volume(&pool, org, unit).await;
    let start = Timestamp::from_second(AT.parse::<Timestamp>().unwrap().as_second() + VOLUME - 100)
        .unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    // The board index serves the time bounds; each partial index serves its status.
    let cases = [
        (
            "time bound",
            SearchFilters {
                entered_after: Some(start),
                ..SearchFilters::default()
            },
            "applications_board_idx",
        ),
        (
            "pending",
            SearchFilters {
                scorecards: Some(ScorecardStatus::Pending),
                ..SearchFilters::default()
            },
            "applications_board_requested_idx",
        ),
        (
            "complete",
            SearchFilters {
                scorecards: Some(ScorecardStatus::Complete),
                ..SearchFilters::default()
            },
            "applications_board_submitted_idx",
        ),
    ];
    for (name, filters, index) in cases {
        for (label, plan) in [
            (
                "column",
                explain_column(&mut tx, unit, job, stage, None, &filters).await,
            ),
            ("board", explain_board(&mut tx, unit, job, &filters).await),
        ] {
            let nodes = plan_nodes(&plan[0]["Plan"]);
            assert!(
                index_node(&nodes, index).is_some(),
                "{name} {label}: {plan}"
            );
            assert!(
                !has_seq_scan_on(&nodes, "applications"),
                "{name} {label}: {plan}"
            );
            assert!(
                !has_seq_scan_on(&nodes, "candidates"),
                "{name} {label}: {plan}"
            );
        }
    }

    // Under a bound, the index node of the column page returns about a page, not the column.
    let filters = SearchFilters {
        entered_after: Some(start),
        ..SearchFilters::default()
    };
    let plan = explain_column(&mut tx, unit, job, stage, None, &filters).await;
    let nodes = plan_nodes(&plan[0]["Plan"]);
    let index = index_node(&nodes, "applications_board_idx").unwrap();
    assert!(
        index["Index Cond"]
            .as_str()
            .unwrap()
            .contains("stage_entered_at >="),
        "{plan}"
    );
    assert!(index["Actual Rows"].as_i64().unwrap() <= 9, "{plan}");
    assert!(
        !nodes.iter().any(|node| node["Node Type"] == "Sort"),
        "{plan}"
    );
}
