//! The pipeline board seed builds the reference dataset of spec §7.9, from a fixed seed.

use ats_core::db;
use ats_core::testing::TestDatabase;
use ats_load::run;
use ats_load::scenario::pipeline_board::{self, Dataset};
use sqlx::{Connection, PgConnection};

#[test]
fn the_seed_reads_no_clock_and_no_random_source() {
    let sql = pipeline_board::SEED_SQL.to_lowercase();
    for banned in [
        "random(",
        "now()",
        "gen_random_uuid",
        "clock_timestamp",
        "current_timestamp",
        "uuid_generate",
    ] {
        assert!(
            !sql.contains(banned),
            "the seed uses {banned}, so two runs would differ"
        );
    }
}

#[tokio::test]
async fn the_seed_builds_the_reference_dataset() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    pool.close().await;
    let mut connection = PgConnection::connect_with(&database.connect_options())
        .await
        .unwrap();

    pipeline_board::seed(&mut connection).await.unwrap();
    // Seeding twice into one database is refused: a run needs a new database.
    assert!(pipeline_board::seed(&mut connection).await.is_err());

    let count = |sql: &'static str| {
        let options = database.connect_options();
        async move {
            let mut connection = PgConnection::connect_with(&options).await.unwrap();
            sqlx::query("SELECT set_config('talvoro.system_access', 'on', false)")
                .execute(&mut connection)
                .await
                .unwrap();
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&mut connection)
                .await
                .unwrap()
        }
    };
    assert_eq!(
        count("SELECT count(*) FROM applications").await,
        120_000 + 50 * 1_000
    );
    assert_eq!(
        count("SELECT count(*) FROM candidates WHERE organization_id = md5('ats-load:org')::uuid")
            .await,
        170_000
    );
    assert_eq!(count("SELECT count(*) FROM candidates").await, 270_000);
    assert_eq!(count("SELECT count(*) FROM (
        SELECT organization_id FROM candidates WHERE organization_id <> md5('ats-load:org')::uuid
        GROUP BY organization_id HAVING count(*) = 5000 AND count(*) FILTER (WHERE talvoro_search_fold(full_name) LIKE '%jose%') > 400
    ) peers").await,20);
    assert_eq!(
        count("SELECT count(DISTINCT lower(email)) FROM candidates").await,
        270_000
    );
    assert_eq!(count("SELECT count(*) FROM jobs").await, 51);
    assert_eq!(count("SELECT count(*) FROM pipeline_stages").await, 51 * 6);
    assert!(
        count("SELECT count(*) FROM candidates WHERE full_name ~ '[^ -~]'").await > 100_000,
        "names include accented letters"
    );

    // Panel rows on 10% of the cards, half requested and half submitted, counters equal to them.
    assert_eq!(
        count("SELECT count(*) FROM scorecard_submissions").await,
        17_000
    );
    assert_eq!(
        count("SELECT count(*) FROM scorecard_submissions WHERE status = 'requested'").await,
        8_500
    );
    assert_eq!(
        count("SELECT sum(scorecards_submitted) FROM applications").await,
        8_500
    );
    assert_eq!(
        pipeline_board::counter_mismatches(&mut connection)
            .await
            .unwrap(),
        0
    );

    // The seed's applications are counted by the triggers, and a wrong count fails the run.
    assert_eq!(
        pipeline_board::stored_count_failure(&mut connection)
            .await
            .unwrap(),
        None
    );
    sqlx::query(
        "UPDATE pipeline_stage_count_entries SET delta = delta + 1
         WHERE id = (SELECT min(id) FROM pipeline_stage_count_entries)",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    assert_eq!(
        pipeline_board::stored_count_failure(&mut connection)
            .await
            .unwrap()
            .as_deref(),
        Some("1 job stages have a stored count that differs from a recount")
    );

    let dataset = Dataset::load(&mut connection).await.unwrap();
    // Both counts that still read an index are index-only scans of the whole large job, or of
    // its pending scorecards.
    let (checks, lost) = pipeline_board::heap_fetches(&mut connection, &dataset)
        .await
        .unwrap();
    assert!(lost.is_empty(), "{lost:?}");
    assert_eq!(checks[0].rows_counted, 120_000);
    assert!(checks[1].rows_counted > 0 && checks[1].rows_counted < 12_000);
    let per_stage = |stage: usize| {
        dataset
            .large_applications
            .iter()
            .filter(|card| card.stage == stage)
            .count()
    };
    assert_eq!(per_stage(1), 100_000, "screening");
    for stage in [0, 2, 3, 4, 5] {
        assert_eq!(per_stage(stage), 4_000);
    }
    assert_eq!(dataset.others.len(), 50);

    // One application in ten shares its stage_entered_at with at least 99 others of its stage.
    let tied = count(
        "SELECT count(*) FROM (
             SELECT count(*) OVER (PARTITION BY job_id, current_stage_id, stage_entered_at) AS group_size
             FROM applications WHERE job_id = (SELECT id FROM jobs WHERE title = 'Volume large job')
         ) grouped WHERE group_size >= 100",
    )
    .await;
    assert_eq!(tied, 12_000);

    // Heap fetches far above 5% of the rows are reported and never fail the run: an update
    // leaves no page of the large job all-visible until the next vacuum, which cannot pass the
    // open transaction.
    sqlx::query("BEGIN").execute(&mut connection).await.unwrap();
    sqlx::query(
        "UPDATE applications SET stage_entered_at = stage_entered_at
         WHERE job_id = (SELECT id FROM jobs WHERE title = 'Volume large job')",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    let (heap, failures) = run::board_checks(&mut connection, &dataset).await.unwrap();
    assert!(heap[0].heap_fetches * 2 > heap[0].rows_counted, "{heap:?}");
    assert!(
        !failures.iter().any(|failure| failure.contains("heap")),
        "{failures:?}"
    );
    // A scorecard counter that differs from a recount of the panel rows fails the run.
    sqlx::query(
        "UPDATE applications SET scorecards_requested = scorecards_requested + 1
         WHERE id = (SELECT application_id FROM scorecard_submissions LIMIT 1)",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    let (_, failures) = run::board_checks(&mut connection, &dataset).await.unwrap();
    assert!(
        failures
            .iter()
            .any(|failure| failure
                .starts_with("1 applications have a scorecard counter that differs")),
        "{failures:?}"
    );
    sqlx::query("ROLLBACK")
        .execute(&mut connection)
        .await
        .unwrap();

    // A count that is no longer an index-only scan fails the run, which still has its report.
    sqlx::query("BEGIN").execute(&mut connection).await.unwrap();
    sqlx::query("DROP INDEX applications_board_requested_idx")
        .execute(&mut connection)
        .await
        .unwrap();
    let (heap, failures) = run::board_checks(&mut connection, &dataset).await.unwrap();
    assert_eq!(heap.len(), 1, "the other count is still reported");
    assert!(
        failures.contains(
            &"the count of the board is not an index-only scan of applications_board_requested_idx"
                .to_owned()
        ),
        "{failures:?}"
    );
    sqlx::query("ROLLBACK")
        .execute(&mut connection)
        .await
        .unwrap();

    // The partition is the row index modulo 50: disjoint, and together the active applications.
    let mut seen = std::collections::HashSet::new();
    for session in 0..50 {
        let owned = dataset.owned_by(session);
        assert!(!owned.is_empty());
        for card in owned {
            assert!(
                card.stage < 4,
                "a session moves only applications in an active stage"
            );
            assert!(
                seen.insert(card.application),
                "two sessions own one application"
            );
        }
    }
    assert_eq!(seen.len(), 100_000 + 3 * 4_000);

    // Every column of the large job has cursors, and a cursor of the large screening column is
    // deep: one every 250 cards.
    assert_eq!(dataset.large.cursors[1].len(), 400);
    assert_eq!(dataset.large.cursors[0].len(), 16);
}
