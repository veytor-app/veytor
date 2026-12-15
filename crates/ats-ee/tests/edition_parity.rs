//! ATS-001 S10 AC 5, spec §9.3: the Enterprise binary `veytor-ee` reproduces the committed
//! edition parity transcript (`crates/ats-diff-oracle/transcripts/edition-parity.txt`), as the
//! Community binary `ats-api` does.
#![cfg(feature = "enterprise")]

use ats_core::testing::TestDatabase;

#[tokio::test]
async fn the_enterprise_binary_reproduces_the_edition_parity_transcript() {
    let test_db = TestDatabase::create().await;
    ats_diff_oracle::assert_edition_parity(env!("CARGO_BIN_EXE_veytor-ee"), &test_db.url()).await;
}
