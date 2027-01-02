//! Verify the production read statements against PostgreSQL's plans, independent of timing.

use serde_json::Value;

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

#[tokio::test]
async fn board_and_column_queries_use_the_indexes_at_volume() {
    const AT: &str = "2026-01-01T00:00:00Z";
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "pipeline-plans").await;
    let job = JobId::from_uuid(testing::pipeline::insert_job(&pool, org, unit).await);
    let mut tx = testing::tenant_tx(&pool, org).await;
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
            FROM generate_series(1, 20000) AS n
            RETURNING id, created_by, created_at, email
        )
        INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id,
                                  current_stage_id, stage_entered_at, source, created_by, created_at, updated_at)
        SELECT gen_random_uuid(), $1, $2, $3, id, $4,
               created_at + make_interval(secs => split_part(email, '-', 2)::integer),
               'staff', created_by, created_at, created_at
        FROM (SELECT id, created_by, created_at, split_part(email, '@', 1) AS email FROM people) p
    ")
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .bind(stage)
    .bind(Uuid::nil())
    .bind(AT)
    .execute(tx.conn())
    .await.unwrap();
    tx.commit().await.unwrap();
    crate::pipeline::counts::fold(&pool).await.unwrap();
    testing::vacuum_all_visible(&pool, "applications").await;
    testing::vacuum_all_visible(&pool, "candidates").await;

    let mut tx = testing::tenant_tx(&pool, org).await;
    sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
        .execute(tx.conn())
        .await
        .unwrap();
    for seconds in [None, Some(10_000), Some(19_997)] {
        let sql = if seconds.is_some() {
            COLUMN_AFTER
        } else {
            COLUMN_PAGE
        };
        let explain = format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}");
        let query = sqlx::query_scalar(&explain)
            .bind(org.as_uuid())
            .bind(unit.as_uuid())
            .bind(job.as_uuid())
            .bind(stage);
        let query = match seconds {
            Some(seconds) => query
                .bind((1_767_225_600_i64 + seconds) * 1_000_000)
                .bind(Uuid::nil()),
            None => query,
        };
        let plan: Value = query.bind(8_i64).fetch_one(tx.conn()).await.unwrap();
        let nodes = plan_nodes(&plan[0]["Plan"]);
        let index = nodes
            .iter()
            .find(|node| node["Index Name"] == "applications_board_idx")
            .unwrap_or_else(|| panic!("{plan}"));
        assert!(index["Actual Rows"].as_i64().unwrap() <= 8, "{plan}");
        if seconds.is_some() {
            assert!(
                index["Index Cond"].as_str().unwrap().contains("ROW("),
                "{plan}"
            );
        }
        assert!(
            !nodes
                .iter()
                .any(|node| node["Node Type"] == "Seq Scan"
                    && node["Relation Name"] == "applications"),
            "{plan}"
        );
        assert!(
            !nodes.iter().any(|node| node["Node Type"] == "Sort"),
            "{plan}"
        );
    }

    sqlx::query("SET LOCAL plan_cache_mode = auto")
        .execute(tx.conn())
        .await
        .unwrap();
    let board_sql = format!("EXPLAIN (ANALYZE, FORMAT JSON) {BOARD}");
    let plan: Value = sqlx::query_scalar(&board_sql)
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(8_i64)
        .fetch_one(tx.conn())
        .await
        .unwrap();
    // The counts come from one stored row per stage; no node reads more applications than the
    // cards of a page, so none counts them.
    let nodes = plan_nodes(&plan[0]["Plan"]);
    let counted: Vec<_> = nodes
        .iter()
        .filter(|node| node["Relation Name"] == "pipeline_stage_count_entries")
        .collect();
    assert_eq!(counted.len(), 1, "{plan}");
    assert!(counted[0]["Actual Rows"].as_f64().unwrap() <= 1.0, "{plan}");
    assert!(
        nodes
            .iter()
            .filter(|node| node["Relation Name"] == "applications")
            .all(|node| node["Actual Rows"].as_f64().unwrap() <= 8.0),
        "{plan}"
    );

    let archive_sql = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        crate::repo::pipeline::STAGE_HAS_APPLICATIONS,
    );
    let plan: Value = sqlx::query_scalar(&archive_sql)
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .fetch_one(tx.conn())
        .await
        .unwrap();
    assert!(
        plan_nodes(&plan[0]["Plan"]).iter().any(|node| {
            node["Index Name"] == "applications_board_idx" && node["Actual Rows"] == 1
        }),
        "{plan}"
    );

    for limit in [1, 100] {
        let (columns, queries) = testing::with_query_trace(board(&mut tx, unit, job, limit)).await;
        assert_eq!(columns.unwrap()[0].cards.len(), usize::from(limit));
        assert_eq!(queries, [BOARD]);
        let (page, queries) =
            testing::with_query_trace(column_page(&mut tx, unit, job, stage, None, limit)).await;
        assert_eq!(page.unwrap().unwrap().len(), usize::from(limit));
        assert_eq!(queries, [COLUMN_PAGE]);
    }

    for _ in 1..20 {
        stages::create(&mut tx, unit, job, "Extra stage", None, AT.parse().unwrap())
            .await
            .unwrap();
    }
    for limit in [1, 100] {
        let (columns, queries) = testing::with_query_trace(board(&mut tx, unit, job, limit)).await;
        let columns = columns.unwrap();
        assert_eq!(columns.len(), 20);
        assert_eq!(
            columns
                .iter()
                .map(|column| column.cards.len())
                .sum::<usize>(),
            usize::from(limit)
        );
        assert_eq!(queries, [BOARD]);
    }

    let columns = board(&mut tx, unit, job, 1).await.unwrap();
    let destinations: Vec<_> = columns
        .iter()
        .filter_map(|row| row.stage.as_ref().map(|stage| stage.id))
        .filter(|&id| id != stage)
        .take(2)
        .collect();
    let moving: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM applications
         WHERE organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND current_stage_id = $4
         ORDER BY stage_entered_at, id LIMIT 2",
    )
    .bind(org.as_uuid()).bind(unit.as_uuid()).bind(job.as_uuid()).bind(stage)
    .fetch_all(tx.conn()).await.unwrap();
    for (&destination, volume) in destinations.iter().zip([1_i64, 1000]) {
        sqlx::query(
            "UPDATE applications SET current_stage_id = $5
             WHERE organization_id = $1 AND business_unit_id = $2 AND job_id = $3
               AND id IN (
                   SELECT id FROM applications WHERE organization_id = $1 AND business_unit_id = $2
                     AND job_id = $3 AND current_stage_id = $4 AND NOT (id = ANY($6))
                   ORDER BY stage_entered_at, id LIMIT $7
               )",
        )
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .bind(destination)
        .bind(&moving)
        .bind(volume)
        .execute(tx.conn())
        .await
        .unwrap();
    }
    // The stored counts are summed once, however many stages read the total.
    let staged: Value = sqlx::query_scalar(&board_sql)
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(8_i64)
        .fetch_one(tx.conn())
        .await
        .unwrap();
    let unscored_sql = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        super::search::BOARD_UNSCORED
    );
    let unscored: Value = sqlx::query_scalar(&unscored_sql)
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(8_i64)
        .bind(None::<i64>)
        .bind(None::<i64>)
        .bind("none")
        .fetch_one(tx.conn())
        .await
        .unwrap();
    for plan in [&staged, &unscored] {
        assert!(
            plan_nodes(&plan[0]["Plan"])
                .iter()
                .filter(|node| node["Relation Name"] == "pipeline_stage_count_entries")
                .all(|node| node["Actual Loops"] == 1),
            "{plan}"
        );
    }
    tx.commit().await.unwrap();

    let queue = testing::pipeline::stage_entry_queue(&pool).await;
    for (application, destination) in moving.into_iter().zip(destinations) {
        use crate::ids::{ApplicationId, PipelineStageId, UserId};
        use crate::pipeline::applications::{Move, MoveItem, move_stage};
        use crate::repo::candidates::CreatedBy;

        const COUNTERS: &str = "
            SELECT relname::text, n_tup_ins, n_tup_upd FROM pg_stat_xact_user_tables
            WHERE n_tup_ins + n_tup_upd + n_tup_del > 0 ORDER BY relname";
        let mut move_tx = testing::tenant_tx(&pool, org).await;
        let before: std::collections::BTreeMap<String, (i64, i64)> =
            sqlx::query_as::<_, (String, i64, i64)>(COUNTERS)
                .fetch_all(move_tx.conn())
                .await
                .unwrap()
                .into_iter()
                .map(|(relation, inserts, updates)| (relation, (inserts, updates)))
                .collect();
        move_stage(
            &mut move_tx,
            unit,
            Move {
                job: None,
                to_stage: PipelineStageId::from_uuid(destination),
                items: vec![MoveItem {
                    application: ApplicationId::from_uuid(application),
                    from_stage: PipelineStageId::from_uuid(stage),
                    expected_revision: 0,
                }],
                moved_by: CreatedBy::User(UserId::from_uuid(Uuid::nil())).into(),
                trace_id: None,
                at: AT.parse().unwrap(),
                candidate_message_provenance: None,
            },
            &queue,
        )
        .await
        .unwrap();
        let written: Vec<(String, i64, i64)> = sqlx::query_as::<_, (String, i64, i64)>(COUNTERS)
            .fetch_all(move_tx.conn())
            .await
            .unwrap()
            .into_iter()
            .filter_map(|(relation, inserts, updates)| {
                let (previous_inserts, previous_updates) =
                    before.get(&relation).copied().unwrap_or_default();
                let inserts = inserts - previous_inserts;
                let updates = updates - previous_updates;
                (inserts != 0 || updates != 0).then_some((relation, inserts, updates))
            })
            .collect();
        assert_eq!(
            written,
            [
                ("applications".into(), 0, 1),
                ("audit_logs".into(), 1, 0),
                ("candidates".into(), 0, 1),
                ("pipeline_events".into(), 1, 0),
                ("pipeline_stage_count_entries".into(), 2, 0),
                ("stage_transitions".into(), 1, 0),
                ("task".into(), 1, 0),
            ]
        );
        drop(move_tx);
    }

    let mut tx = testing::tenant_tx(&pool, org).await;
    // Verify the index on the stored key in an isolated transaction as its owner. The board and
    // column checks above run with forced RLS. Partial matching through RLS is a search concern.
    sqlx::query("ALTER TABLE candidates NO FORCE ROW LEVEL SECURITY")
        .execute(tx.conn())
        .await
        .unwrap();
    let plan: Value = sqlx::query_scalar(
        "
        EXPLAIN (ANALYZE, FORMAT JSON)
        SELECT id FROM candidates
        WHERE organization_id = $1 AND business_unit_id = $2
          AND search_key LIKE '%' || public.talvoro_search_fold($3) || '%'
    ",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind("needle")
    .fetch_one(tx.conn())
    .await
    .unwrap();
    assert!(
        plan_nodes(&plan[0]["Plan"])
            .iter()
            .any(|node| node["Index Name"] == "candidates_search_idx"),
        "{plan}"
    );
    drop(tx);
}

#[test]
fn pipeline_reads_never_use_offset() {
    for sql in [
        BOARD,
        COLUMN_PAGE,
        COLUMN_AFTER,
        FOR_CANDIDATE,
        HISTORY,
        GET_CARD,
        super::search::BOARD_FILTERED_SQL,
        super::search::BOARD_SEARCHED_SQL,
        super::search::BOARD_UNSCORED,
        super::search::COLUMN_FILTERED_SQL,
        super::search::COLUMN_SEARCHED_SQL,
    ] {
        assert!(!sql.to_ascii_uppercase().contains("OFFSET"));
    }
}

#[test]
fn keyset_pages_match_timestamp_and_id_order_with_ties() {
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
        let (org, unit) = testing::create_organization(&pool, "pipeline-page-model").await;
        let job = JobId::from_uuid(testing::pipeline::insert_job(&pool, org, unit).await);
        let mut tx = testing::tenant_tx(&pool, org).await;
        let stage = stages::create(&mut tx, unit, job, "Screening", None, Timestamp::UNIX_EPOCH)
            .await
            .unwrap()
            .id;
        tx.commit().await.unwrap();
        (database, pool, org, unit, job, stage)
    });

    let cases = (prop::collection::vec(0_i64..12, 1..=45), 1_u16..=10);
    TestRunner::new(Config::with_cases(32)).run(&cases, |(times, limit)| {
        runtime.block_on(async {
            let mut tx = testing::tenant_tx(&pool, org).await;
            let mut model: Vec<_> = times.into_iter().map(|time| (time, Uuid::new_v4())).collect();
            sqlx::query("
                WITH people AS (
                    INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, created_by,
                                            last_activity_at, retention_until, created_at)
                    SELECT id, $1, $2, 'Candidate', id || '@example.com',
                           jsonb_build_object('kind','user','id',$7::uuid), now(), now(), now()
                    FROM unnest($5::uuid[]) AS input(id)
                    RETURNING id, created_by
                )
                INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id, current_stage_id,
                                          stage_entered_at, source, created_by, created_at, updated_at)
                SELECT p.id, $1, $2, $3, p.id, $4, to_timestamp(input.seconds::float8), 'staff', p.created_by, now(), now()
                FROM unnest($5::uuid[], $6::bigint[]) AS input(id, seconds) JOIN people p USING (id)
            ")
            .bind(org.as_uuid()).bind(unit.as_uuid()).bind(job.as_uuid()).bind(stage)
            .bind(model.iter().map(|&(_, id)| id).collect::<Vec<_>>())
            .bind(model.iter().map(|&(seconds, _)| seconds).collect::<Vec<_>>())
            .bind(Uuid::nil()).execute(tx.conn()).await.unwrap();
            model.sort_unstable();
            let mut observed = Vec::new();
            let mut cursor = None;
            loop {
                let mut cards = column_page(&mut tx, unit, job, stage, cursor, limit + 1).await.unwrap().unwrap();
                let more = cards.len() > usize::from(limit);
                cards.truncate(usize::from(limit));
                observed.extend(cards.iter().map(|card| (card.stage_entered_at / 1_000_000, card.id)));
                prop_assert!(observed.len() <= model.len());
                if !more { break; }
                cursor = Cursor::decode(&cards.last().unwrap().cursor());
                prop_assert!(cursor.is_some());
            }
            prop_assert_eq!(observed, model);
            Ok(())
        })
    }).unwrap();
    runtime.block_on(pool.close());
}

fn only_in_where(source: &str, key: &str) -> bool {
    let clauses = [
        "WHERE",
        "SELECT",
        "FROM",
        "JOIN",
        "ON",
        "USING",
        "SET",
        "VALUES",
        "RETURNING",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "UNION",
        "FILTER",
        "OVER",
    ];
    let mut clause = String::new();
    for token in source.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if token.eq_ignore_ascii_case(key) && clause != "WHERE" {
            return false;
        }
        if let Some(found) = clauses
            .iter()
            .find(|clause| token.eq_ignore_ascii_case(clause))
        {
            clause.clear();
            clause.push_str(found);
        }
    }
    true
}

/// The whole-row expressions of `candidates` in `source`: each would carry the stored key.
fn whole_rows_of_candidates(source: &str) -> Vec<String> {
    let text = source
        .replace("/*tenant*/", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let words: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect();
    let mut aliases = vec!["candidates".to_owned()];
    for (index, word) in words.iter().enumerate() {
        if *word == "candidates" {
            let next = words.get(index + 1).copied().unwrap_or_default();
            let alias = if next == "AS" {
                words.get(index + 2).copied().unwrap_or_default()
            } else {
                next
            };
            if !alias.is_empty() && alias.len() <= 2 {
                aliases.push(alias.to_owned());
            }
        }
    }
    let squeezed = text.replace(' ', "").to_lowercase();
    let mut found: Vec<String> = aliases
        .iter()
        .flat_map(|alias| {
            [
                format!("to_jsonb({alias})"),
                format!("to_json({alias})"),
                format!("row_to_json({alias})"),
                format!("select{alias}.*"),
                format!(",{alias}.*"),
                format!("returning{alias}.*"),
            ]
        })
        .chain([
            "select*fromcandidates".to_owned(),
            "select*frompublic.candidates".to_owned(),
        ])
        .filter(|expression| squeezed.contains(expression.as_str()))
        .collect();
    found.sort();
    found.dedup();
    found
}

#[test]
fn candidate_search_key_never_appears_in_a_read_projection() {
    use std::fs;
    use std::path::PathBuf;

    let key = concat!("talvoro_candidate_", "search_key");
    assert!(only_in_where(
        &format!("SELECT id FROM candidates WHERE {key}(full_name, email) LIKE $1"),
        key
    ));
    assert!(!only_in_where(
        &format!("SELECT {key}(full_name, email) FROM candidates WHERE id = $1"),
        key
    ));
    assert!(!only_in_where(
        &format!("SELECT id FROM candidates WHERE id = $1 ORDER BY {key}(full_name, email)"),
        key
    ));
    assert_eq!(
        whole_rows_of_candidates("SELECT to_jsonb(c) FROM candidates c WHERE id = $1"),
        ["to_jsonb(c)"]
    );
    assert_eq!(
        whole_rows_of_candidates("SELECT c.* FROM public.candidates AS c"),
        ["selectc.*"]
    );
    assert_eq!(
        whole_rows_of_candidates("UPDATE candidates SET phone = $1 RETURNING candidates.*"),
        ["returningcandidates.*"]
    );
    assert!(whole_rows_of_candidates("SELECT c.id, count(*) FROM candidates c").is_empty());

    // The stored column (ADR 0008 section 6) is named by production code in search conditions
    // only; tests read it to prove what it holds.
    let column = concat!("search_", "key");
    let crates = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut sources: Vec<PathBuf> = fs::read_dir(&crates)
        .unwrap()
        .map(|member| member.unwrap().path().join("src"))
        .collect();
    while let Some(path) = sources.pop() {
        if path.is_dir() {
            sources.extend(
                fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.ends_with(".rs") || name.ends_with("tests.rs") {
            continue;
        }
        let code: String = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            only_in_where(&code, column),
            "{column} appears outside WHERE in {}",
            path.display()
        );
        assert_eq!(
            whole_rows_of_candidates(&code),
            Vec::<String>::new(),
            "{}",
            path.display()
        );
    }

    let mut to_visit = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")];
    while let Some(directory) = to_visit.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                if entry.file_name() != "target" {
                    to_visit.push(path);
                }
                continue;
            }
            if !matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("rs" | "sql")
            ) {
                continue;
            }
            // The stored key's own tests write the generation expression (ADR 0008 §6).
            if path.ends_with("ats-core/tests/search_key.rs") {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            assert!(
                only_in_where(&source, key),
                "{key} appears outside WHERE in {}",
                path.display()
            );
        }
    }
}
