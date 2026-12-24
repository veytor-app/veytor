//! The parse job's extraction through the sandboxed child: what each way of failing means for
//! the parse (resume matching spec §6.1 step 6).

use ats_core::resumes::job::{ExtractionFailure, TextExtractor};
use ats_core::resumes::{Extractor, ParseFailureCode};
use ats_workers::extraction::Launcher;
use ats_workers::resume_jobs::SandboxExtractor;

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
