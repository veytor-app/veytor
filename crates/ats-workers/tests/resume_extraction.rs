//! The parse job's extraction through the sandboxed child: what each way of failing means for
//! the parse (resume matching spec §6.1 step 6).

use ats_core::db;
use ats_core::queue::{PARSE_RESUME_QUEUE, ParseResumeInput, ResumeQueue};
use ats_core::resumes::job::{ExtractionFailure, TextExtractor};
use ats_core::resumes::{Extractor, ParseFailureCode};
use ats_core::testing::TestDatabase;
use ats_workers::extraction::Launcher;
use ats_workers::resume_jobs::{ResumeQueues, SandboxExtractor};
use uuid::Uuid;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_hostile_file_fails_the_parse_with_a_document_code() {
    let extractor = SandboxExtractor::with(Launcher::new(env!("CARGO_BIN_EXE_ats-sandbox-probe")));
    for format in [Extractor::PdfText, Extractor::DocxText] {
        let failure = extractor.extract(format, b"not a document").await.err();
        assert_eq!(
            failure,
            Some(ExtractionFailure::Document(ParseFailureCode::Unreadable))
        );
    }
}

#[tokio::test]
async fn a_host_that_cannot_start_the_child_is_no_fault_of_the_document() {
    let extractor = SandboxExtractor::with(Launcher::new("/nonexistent/veytor-extract"));
    let failure = extractor
        .extract(Extractor::PdfText, b"%PDF-1.4")
        .await
        .err();
    assert_eq!(failure, Some(ExtractionFailure::Operator));
}

/// A parse outlives any host or storage outage: the queue never gives up on it.
#[tokio::test]
async fn the_queue_never_gives_up_on_a_parse() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let queues = ResumeQueues::build(pool.clone()).await.expect("the queues");
    let mut connection = pool.acquire().await.expect("a connection");
    let input = ParseResumeInput {
        organization_id: Uuid::new_v4(),
        business_unit_id: Uuid::new_v4(),
        candidate_id: Uuid::new_v4(),
        parse_id: Uuid::new_v4(),
    };
    queues
        .parse(&mut connection, &input)
        .await
        .expect("enqueue");
    let attempts: i32 = sqlx::query_scalar(
        "SELECT (retry_policy).max_attempts FROM underway.task WHERE task_queue_name = $1",
    )
    .bind(PARSE_RESUME_QUEUE)
    .fetch_one(&pool)
    .await
    .expect("the task");
    assert_eq!(attempts, i32::MAX);
}
