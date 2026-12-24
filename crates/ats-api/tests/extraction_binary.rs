//! The server binary is its own extraction child (ADR 0016 A1): it must hand over to the child
//! before anything starts a thread, or it cannot isolate itself and every extraction fails.

#![cfg(target_os = "linux")]

use ats_workers::extraction::Launcher;

/// One page that says "Visible resume". It has no cross-reference table, which the reader
/// rebuilds.
const PDF: &str = "%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj
4 0 obj << /Length 52 >>
stream
BT /F1 12 Tf 72 720 Td (Visible resume) Tj ET
endstream
endobj
5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj
trailer << /Root 1 0 R /Size 6 >>
%%EOF
";

#[tokio::test]
async fn the_server_binary_extracts_as_its_own_child() {
    let extraction = Launcher::new(env!("CARGO_BIN_EXE_ats-api"))
        .arg(ats_workers::resume_jobs::EXTRACT_COMMAND)
        .arg("pdf")
        .extract(PDF.as_bytes())
        .await
        .expect("the child isolates itself and answers")
        .expect("the fixture is readable");
    assert!(
        extraction.source_text.contains("Visible resume"),
        "{:?}",
        extraction.source_text
    );
}
