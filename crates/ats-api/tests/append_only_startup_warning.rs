//! ATS-002 S3 AC 1: the startup warning while the API's database role can change the
//! append-only tables.
//!
//! This test captures logs with a thread-local subscriber, so it has this binary to itself: a
//! test running beside it on another thread could register the warning's callsite while no
//! subscriber listens and leave it disabled.

mod common;

use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::testing::TestDatabase;
use common::get;

fn config_for(test_db: &TestDatabase) -> ApiConfig {
    let mut config = ApiConfig::from_lookup(|name| match name {
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "SPAM_NETWORK_KEY" => Some(ats_core::testing::TEST_SPAM_NETWORK_KEY.to_owned()),
        "SCHEDULING_LINK_KEY" => Some(ats_core::testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "DATABASE_URL" => Some(test_db.url()),
        "VEYTOR_MIGRATE_ON_START" => Some("true".to_owned()),
        _ => None,
    })
    .expect("config");
    config.database = test_db.settings();
    config
}

/// ATS-002 S3 AC 1: with the single role of CI and development, which owns the tables, the API
/// logs one startup warning naming the append-only tables, and still starts.
#[tokio::test]
async fn a_role_that_can_change_the_append_only_tables_gets_one_startup_warning() {
    let test_db = TestDatabase::create().await;
    let logs = common::CapturedLogs::default();
    let api = {
        let _guard = logs.install();
        PreparedApi::prepare(&config_for(&test_db))
            .await
            .expect("prepare")
    };
    let response = get(&api.router(), "/readyz").await;
    assert_eq!(response.status, 200, "{}", response.text);

    let contents = logs.contents();
    let warnings: Vec<&str> = contents
        .lines()
        .filter(|line| line.contains("append-only tables"))
        .collect();
    assert_eq!(warnings.len(), 1, "{contents}");
    assert!(warnings[0].contains("WARN"), "{}", warnings[0]);
    for table in ats_core::privacy::append_only::APPEND_ONLY_TABLES {
        assert!(warnings[0].contains(table), "{}", warnings[0]);
    }
}
