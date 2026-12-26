//! The search and filter statements against PostgreSQL: paging, counts, and plans.
//!
//! Plans are captured from the production statements through the tenant transaction, so row-level
//! security applies as it does in production, with `ANALYZE` run after the seed.

use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use super::search::board_statement;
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
        testing::vacuum_all_visible(pool, table).await;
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
    let sql = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        if filters.q.is_some() {
            COLUMN_SEARCHED_SQL
        } else {
            COLUMN_FILTERED_SQL
        }
    );
    let query = sqlx::query_scalar(&sql)
        .persistent(false)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .bind(8_i64)
        .bind(cursor.map(|cursor| cursor.0))
        .bind(cursor.map(|cursor| cursor.1))
        .bind(filters.entered_after.map(micros))
        .bind(filters.entered_before.map(micros))
        .bind(filters.scorecards.map(|status| status.as_str()));
    let query = match filters.q.as_deref() {
        Some(term) => query.bind(term),
        None => query,
    };
    query.fetch_one(tx.conn()).await.unwrap()
}

async fn explain_board(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    filters: &SearchFilters,
) -> Value {
    let sql = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        board_statement(filters)
    );
    let query = sqlx::query_scalar(&sql)
        .persistent(false)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(8_i64)
        .bind(filters.entered_after.map(micros))
        .bind(filters.entered_before.map(micros))
        .bind(filters.scorecards.map(|status| status.as_str()));
    let query = match filters.q.as_deref() {
        Some(term) => query.bind(term),
        None => query,
    };
    query.fetch_one(tx.conn()).await.unwrap()
}

/// Every node of the plan that reads the `applications` table itself (an index or heap scan).
fn application_scans<'a>(nodes: &[&'a Value]) -> Vec<&'a Value> {
    nodes
        .iter()
        .copied()
        .filter(|node| node["Relation Name"] == "applications")
        .collect()
}

#[tokio::test]
async fn the_unscored_board_counts_by_subtraction_from_the_partial_indexes() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "pipeline-search-unscored").await;
    let (job, _) = seed_volume(&pool, org, unit).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let filters = SearchFilters {
        scorecards: Some(ScorecardStatus::None),
        ..SearchFilters::default()
    };

    let plan = explain_board(&mut tx, unit, job, &filters).await;
    let nodes = plan_nodes(&plan[0]["Plan"]);
    for index in [
        "applications_board_requested_idx",
        "applications_board_submitted_idx",
    ] {
        assert!(index_node(&nodes, index).is_some(), "{index}: {plan}");
    }
    // The totals are stored counts and the matched count subtracts: nothing reads the column.
    let whole_column = application_scans(&nodes)
        .into_iter()
        .filter(|node| node["Actual Rows"].as_f64().unwrap() > (VOLUME / 2) as f64)
        .count();
    assert_eq!(whole_column, 0, "{plan}");

    let Searched::Found(columns) = board_filtered(&mut tx, unit, job, 8, &filters)
        .await
        .unwrap()
    else {
        panic!("no term");
    };
    let matched: i64 = columns.iter().filter_map(|c| c.matched_count).sum();
    assert_eq!(matched, VOLUME - VOLUME / 100 * 2);
}

#[tokio::test]
async fn a_searched_board_joins_the_matches_to_the_applications_once() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "pipeline-search-once").await;
    let (job, _) = seed_volume(&pool, org, unit).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    // Two stages more: the number of reads of the table must not grow with the stages.
    for name in ["Interview", "Offer"] {
        stages::create(&mut tx, unit, job, name, None, AT.parse().unwrap())
            .await
            .unwrap();
    }
    let filters = SearchFilters {
        q: Some("candidate".into()),
        ..SearchFilters::default()
    };

    let plan = explain_board(&mut tx, unit, job, &filters).await;
    let nodes = plan_nodes(&plan[0]["Plan"]);
    // The matches are read once, from the unique index on the job and the candidate. The stage
    // totals are stored counts, and each stage reads back only the rows of its page.
    let (matches, pages): (Vec<_>, Vec<_>) = application_scans(&nodes)
        .into_iter()
        .partition(|node| node["Index Name"] == "applications_job_candidate_key");
    assert_eq!(matches.len(), 1, "{plan}");
    assert_eq!(matches[0]["Node Type"], "Index Only Scan", "{plan}");
    assert_eq!(matches[0]["Actual Loops"], 1, "{plan}");
    for page in pages {
        assert!(page["Actual Rows"].as_f64().unwrap() <= 1.0, "{plan}");
    }
}

#[tokio::test]
async fn a_common_term_fills_the_column_page_without_reading_the_whole_match_set() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "pipeline-search-common").await;
    let (job, stage) = seed_volume(&pool, org, unit).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let filters = SearchFilters {
        q: Some("candidate".into()),
        ..SearchFilters::default()
    };

    let plan = explain_column(&mut tx, unit, job, stage, None, &filters).await;
    let nodes = plan_nodes(&plan[0]["Plan"]);
    let function = nodes
        .iter()
        .find(|node| node["Function Name"] == "talvoro_search_candidates")
        .unwrap();
    assert_eq!(function["Actual Loops"], 0, "{plan}");
    assert!(!has_seq_scan_on(&nodes, "applications"), "{plan}");
    assert!(!has_seq_scan_on(&nodes, "candidates"), "{plan}");
    let walk = index_node(&nodes, "applications_board_idx").unwrap();
    assert!(walk["Actual Rows"].as_f64().unwrap() <= 16.0, "{plan}");
}

/// Adds one application per name to `stage`, `stage_entered_at` one second apart from `first`.
async fn seed_names(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
    first: i64,
    names: &[String],
) {
    let ids: Vec<Uuid> = names.iter().map(|_| Uuid::new_v4()).collect();
    let organization = tx.organization_id().as_uuid();
    sqlx::query(
        "WITH input AS (
             SELECT * FROM unnest($5::uuid[], $6::text[]) WITH ORDINALITY AS i(id, name, n)
         ), people AS (
             INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email,
                                     created_by, last_activity_at, retention_until, created_at)
             SELECT id, $1, $2, name, id || '@example.test',
                    jsonb_build_object('kind', 'user', 'id', $1::uuid), now(), now(), now()
             FROM input
             RETURNING id, created_by
         )
         INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id,
                                   current_stage_id, stage_entered_at, source, created_by,
                                   created_at, updated_at)
         SELECT i.id, $1, $2, $3, i.id, $4, to_timestamp(($7 + i.n)::float8), 'staff',
                p.created_by, now(), now()
         FROM input i JOIN people p USING (id)",
    )
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .bind(stage)
    .bind(ids)
    .bind(names.to_vec())
    .bind(first)
    .execute(tx.conn())
    .await
    .unwrap();
}

/// Every page of a searched column, as application IDs.
async fn all_pages(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
    limit: u16,
    filters: &SearchFilters,
) -> Vec<Uuid> {
    let mut found = Vec::new();
    let mut cursor = None;
    loop {
        let Searched::Found(Some(mut cards)) =
            column_page_filtered(tx, unit, job, stage, cursor, limit + 1, filters)
                .await
                .unwrap()
        else {
            panic!("the column exists and the term is usable");
        };
        let more = cards.len() > usize::from(limit);
        cards.truncate(usize::from(limit));
        found.extend(cards.iter().map(|card| card.id));
        if !more {
            return found;
        }
        cursor = Cursor::decode(&cards.last().unwrap().cursor());
    }
}

/// The matches of a stage as the statements that the stored key replaces found them: the key is
/// folded again from the name and the email.
async fn replaced_matches(tx: &mut TenantTx, stage: Uuid, filters: &SearchFilters) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT a.id FROM applications a
         JOIN candidates c ON c.id = a.candidate_id
         WHERE a.current_stage_id = $1
           AND ($3::bigint IS NULL OR a.stage_entered_at >= to_timestamp($3::bigint / 1000000))
           AND ($4::bigint IS NULL OR a.stage_entered_at < to_timestamp($4::bigint / 1000000))
           AND public.talvoro_candidate_search_key(c.full_name, c.email) LIKE '%' ||
               replace(replace(replace(public.talvoro_search_fold($2), '\\', '\\\\'),
                               '%', '\\%'), '_', '\\_') || '%'
         ORDER BY a.stage_entered_at, a.id",
    )
    .bind(stage)
    .bind(filters.q.clone())
    .bind(filters.entered_after.map(micros))
    .bind(filters.entered_before.map(micros))
    .fetch_all(tx.conn())
    .await
    .unwrap()
}

/// The matches lie on both sides of the 2,000 cards that a column page walks, so one paging run
/// crosses from a page that the walk fills to pages that the match set answers.
#[tokio::test]
async fn pages_are_the_same_on_both_sides_of_the_walk() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "pipeline-search-walk").await;
    let job = JobId::from_uuid(testing::pipeline::insert_job(&pool, org, unit).await);
    let mut tx = testing::tenant_tx(&pool, org).await;
    let stage = stages::create(&mut tx, unit, job, "Screening", None, Timestamp::UNIX_EPOCH)
        .await
        .unwrap()
        .id;
    let names: Vec<String> = (0..4_500)
        .map(|n| match n {
            0..6 | 1_998..2_004 | 4_490.. => format!("Jos\u{e9} {n}"),
            _ => format!("Nobody {n}"),
        })
        .collect();
    seed_names(&mut tx, unit, job, stage, 0, &names).await;

    for term in ["jose", "nobody", "zzz"] {
        let filters = SearchFilters {
            q: Some(term.to_owned()),
            ..SearchFilters::default()
        };
        let expected = replaced_matches(&mut tx, stage, &filters).await;
        let limit = if term == "nobody" { 100 } else { 4 };
        assert_eq!(
            all_pages(&mut tx, unit, job, stage, limit, &filters).await,
            expected,
            "{term}"
        );
    }
}

#[test]
fn searched_reads_find_what_the_replaced_statements_found() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    const NAMES: [&str; 9] = [
        "Jos\u{e9} Alvarez",
        "JOSE\u{301} Lima",
        "Ana Lima",
        "100% Remote",
        "snake_case Person",
        "Back\\slash Person",
        "\u{141}ukasz \u{d8}re",
        "Stra\u{df}e Weiss",
        "Zoe Nobody",
    ];
    const TERMS: [&str; 16] = [
        "jose",
        "JOS\u{c9}",
        "jose\u{301}",
        "lim",
        "person",
        "example",
        "100% r",
        "ake_cas",
        "ack\\s",
        "lukasz",
        "strasse",
        "nobody",
        "zzz",
        "ab",
        "@@@",
        "e\u{301}e\u{301}",
    ];

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_database, pool, org, unit, job, stage) = runtime.block_on(async {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "pipeline-search-same").await;
        let job = JobId::from_uuid(testing::pipeline::insert_job(&pool, org, unit).await);
        let mut tx = testing::tenant_tx(&pool, org).await;
        let stage = stages::create(&mut tx, unit, job, "Screening", None, Timestamp::UNIX_EPOCH)
            .await
            .unwrap()
            .id;
        tx.commit().await.unwrap();
        (database, pool, org, unit, job, stage)
    });

    let cases = (
        prop::collection::vec(0..NAMES.len(), 1..=30),
        1_u16..=6,
        0..TERMS.len(),
        prop::option::of(0_i64..20),
        prop::option::of(0_i64..30),
    );
    TestRunner::new(Config::with_cases(60))
        .run(&cases, |(people, limit, term, after, before)| {
            runtime.block_on(async {
                let mut tx = testing::tenant_tx(&pool, org).await;
                let names: Vec<String> = people
                    .iter()
                    .map(|&person| NAMES[person].to_owned())
                    .collect();
                seed_names(&mut tx, unit, job, stage, 0, &names).await;
                let filters = SearchFilters {
                    q: Some(TERMS[term].to_owned()),
                    entered_after: after.map(|s| Timestamp::from_second(s).unwrap()),
                    entered_before: before.map(|s| Timestamp::from_second(s).unwrap()),
                    scorecards: None,
                };
                let board = board_filtered(&mut tx, unit, job, limit + 1, &filters)
                    .await
                    .unwrap();
                // Terms without three letters or digits, the last three, scan nothing.
                if term >= TERMS.len() - 3 {
                    prop_assert!(matches!(board, Searched::TermTooShort));
                    let column =
                        column_page_filtered(&mut tx, unit, job, stage, None, limit + 1, &filters)
                            .await
                            .unwrap();
                    prop_assert!(matches!(column, Searched::TermTooShort));
                    return Ok(());
                }
                let expected = replaced_matches(&mut tx, stage, &filters).await;
                prop_assert_eq!(
                    &all_pages(&mut tx, unit, job, stage, limit, &filters).await,
                    &expected
                );
                let Searched::Found(columns) = board else {
                    panic!("the term is usable");
                };
                let column = columns
                    .iter()
                    .find(|column| column.stage.as_ref().is_some_and(|s| s.id == stage))
                    .unwrap();
                prop_assert_eq!(
                    column.matched_count,
                    Some(i64::try_from(expected.len()).unwrap())
                );
                let first: Vec<Uuid> = column.cards.iter().map(|card| card.id).collect();
                prop_assert_eq!(
                    &first[..],
                    &expected[..expected.len().min(usize::from(limit) + 1)]
                );
                Ok(())
            })
        })
        .unwrap();
    runtime.block_on(pool.close());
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

/// The scan counters of this transaction alone (they need no flush and no other backend).
async fn search_index_counters(tx: &mut crate::tenancy::TenantTx) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT pg_stat_get_xact_numscans('public.candidates_search_idx'::regclass),
                pg_stat_get_xact_tuples_returned('public.candidates_search_idx'::regclass),
                coalesce((SELECT seq_scan FROM pg_stat_xact_user_tables WHERE relname = 'candidates'), 0)",
    )
    .fetch_one(tx.conn())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_rare_term_reads_the_trigram_index_and_never_scans_candidates() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    // The search function runs outside row-level security as the role the deployment creates
    // (docs/deployment/database.md). Without the role the migration keeps the function under the
    // policy, PostgreSQL cannot push the trigram match into the index, and this test fails.
    let owner: Option<String> = sqlx::query_scalar(
        "SELECT pg_get_userbyid(proowner) FROM pg_proc WHERE proname = 'talvoro_search_candidates'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        owner.as_deref(),
        Some("talvoro_search_owner"),
        "the search function must belong to talvoro_search_owner (a role with BYPASSRLS)"
    );
    let (org, unit) = testing::create_organization(&pool, "pipeline-search-q").await;
    let (job, stage) = seed_volume(&pool, org, unit).await;
    let filters = SearchFilters {
        q: Some("needle".to_owned()),
        ..SearchFilters::default()
    };

    // Production plans, captured with EXPLAIN (ANALYZE, FORMAT JSON) after ANALYZE.
    let mut tx = testing::tenant_tx(&pool, org).await;
    for (label, plan) in [
        (
            "column",
            explain_column(&mut tx, unit, job, stage, None, &filters).await,
        ),
        ("board", explain_board(&mut tx, unit, job, &filters).await),
    ] {
        let nodes = plan_nodes(&plan[0]["Plan"]);
        assert!(!has_seq_scan_on(&nodes, "applications"), "{label}: {plan}");
        assert!(!has_seq_scan_on(&nodes, "candidates"), "{label}: {plan}");
        assert!(
            nodes
                .iter()
                .any(|node| node["Function Name"] == "talvoro_search_candidates"),
            "{label}: {plan}"
        );
        let hits = nodes
            .iter()
            .find(|node| node["Function Name"] == "talvoro_search_candidates")
            .unwrap();
        assert_eq!(hits["Actual Rows"], 1, "{label}: {plan}");
    }
    drop(tx);

    // Inside the function the plan is not visible to EXPLAIN, so the statistics prove it: the
    // trigram index was scanned, the unit's entries were not read, and no sequential scan ran.
    let mut tx = testing::tenant_tx(&pool, org).await;
    let before = search_index_counters(&mut tx).await;
    let Searched::Found(Some(cards)) =
        column_page_filtered(&mut tx, unit, job, stage, None, 9, &filters)
            .await
            .unwrap()
    else {
        panic!("the column exists");
    };
    assert_eq!(cards.len(), 1);
    let after = search_index_counters(&mut tx).await;
    drop(tx);
    assert!(
        after.0 > before.0,
        "the search index was not scanned: {before:?} {after:?}"
    );
    assert!(
        after.1 - before.1 <= 10,
        "the search read the unit's entries: {before:?} {after:?}"
    );
    assert_eq!(
        after.2, before.2,
        "candidates were scanned: {before:?} {after:?}"
    );
}

#[tokio::test]
async fn the_search_function_never_names_another_organization_unit_or_session() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "search-a").await;
    let (other_org, other_unit) = testing::create_organization(&pool, "search-b").await;
    let second_unit = testing::create_business_unit(&pool, org, "Second").await;
    let user = testing::insert_user(
        &pool,
        org,
        "a@example.com",
        crate::auth::OrgRole::Owner,
        None,
    )
    .await;
    let other_user = testing::insert_user(
        &pool,
        other_org,
        "b@example.com",
        crate::auth::OrgRole::Owner,
        None,
    )
    .await;
    let now = AT.parse().unwrap();
    let here = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Zara Here",
        "zara@here.example",
        now,
    )
    .await;
    let second = testing::insert_candidate(
        &pool,
        org,
        second_unit,
        user,
        "Zeno Second",
        "zeno@second.example",
        now,
    )
    .await;
    let elsewhere = testing::insert_candidate(
        &pool,
        other_org,
        other_unit,
        other_user,
        "Zebulon Elsewhere",
        "zebulon@elsewhere.example",
        now,
    )
    .await;

    let call = |org: Uuid, unit: Uuid, term: &'static str| {
        let pool = pool.clone();
        async move {
            let mut tx =
                testing::tenant_tx(&pool, crate::ids::OrganizationId::from_uuid(org)).await;
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT h FROM public.talvoro_search_candidates($1, $2, $3) AS h",
            )
            .bind(org)
            .bind(unit)
            .bind(term)
            .fetch_all(tx.conn())
            .await
            .unwrap();
            ids
        }
    };
    let (a, ua, b, ub, u2) = (
        org.as_uuid(),
        unit.as_uuid(),
        other_org.as_uuid(),
        other_unit.as_uuid(),
        second_unit.as_uuid(),
    );
    // Its own unit, found with and without accents or case.
    assert_eq!(call(a, ua, "ZARA").await, [here.as_uuid()]);
    assert_eq!(call(a, u2, "zeno@second").await, [second.as_uuid()]);
    // Another unit of the same organization, and another organization's unit, name nothing.
    assert!(call(a, ua, "zeno").await.is_empty());
    assert!(call(a, u2, "zara").await.is_empty());
    assert!(call(a, ub, "zebulon").await.is_empty());
    // Another organization's ID never works from this session, even with its own unit and name.
    assert_eq!(
        call(b, ub, "zebulon").await,
        [elsewhere.as_uuid()],
        "its own session finds it"
    );
    let mut tx = testing::tenant_tx(&pool, org).await;
    let foreign: Vec<Uuid> = sqlx::query_scalar(
        "SELECT h FROM public.talvoro_search_candidates($1, $2, 'zebulon') AS h",
    )
    .bind(b)
    .bind(ub)
    .fetch_all(tx.conn())
    .await
    .unwrap();
    assert!(foreign.is_empty());
    drop(tx);
    // No tenant session, no NULL, and a term without a usable trigram return nothing.
    let none: Vec<Uuid> =
        sqlx::query_scalar("SELECT h FROM public.talvoro_search_candidates($1, $2, 'zara') AS h")
            .bind(a)
            .bind(ua)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(none.is_empty());
    // A NULL organization, unit or term returns nothing, from a session of the right tenant.
    let mut tx = testing::tenant_tx(&pool, org).await;
    for (organization, unit, term) in [
        (None, Some(ua), Some("zara")),
        (Some(a), None, Some("zara")),
        (Some(a), Some(ua), None),
    ] {
        let found: Vec<Uuid> =
            sqlx::query_scalar("SELECT h FROM public.talvoro_search_candidates($1, $2, $3) AS h")
                .bind(organization)
                .bind(unit)
                .bind(term)
                .fetch_all(tx.conn())
                .await
                .unwrap();
        assert!(found.is_empty(), "{organization:?} {unit:?} {term:?}");
    }
    drop(tx);
    for term in ["za", "@@@", "-.-", ""] {
        assert!(call(a, ua, term).await.is_empty(), "{term}");
    }
    assert_eq!(call(b, ub, "zebulon").await, [elsewhere.as_uuid()]);
}
