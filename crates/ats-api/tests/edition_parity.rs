//! ATS-001 S10 AC 5, spec §9.3: the Community binary `ats-api` reproduces the committed edition
//! parity transcript (`crates/ats-diff-oracle/transcripts/edition-parity.txt`). The Enterprise
//! package runs the same scenario against the Enterprise binary.

use ats_core::testing::TestDatabase;

#[tokio::test]
async fn the_community_binary_reproduces_the_edition_parity_transcript() {
    let test_db = TestDatabase::create().await;
    ats_diff_oracle::assert_edition_parity(env!("CARGO_BIN_EXE_ats-api"), &test_db.url(), None)
        .await;
}

/// Enterprise license spec §10, D2: the Community side of the differential proof. The Enterprise
/// package's fallback runs match the same expectation, so their transcripts equal this one.
#[tokio::test]
async fn the_community_binary_answers_the_community_edition_unnormalized() {
    let test_db = TestDatabase::create().await;
    ats_diff_oracle::assert_fallback_parity(
        env!("CARGO_BIN_EXE_ats-api"),
        &test_db.url(),
        None,
        false,
    )
    .await;
}
