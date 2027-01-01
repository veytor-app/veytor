//! ATS-001 S1 AC 2d: the API refuses to start when its database role is a superuser or has
//! `BYPASSRLS`, naming the reason, unless `DATABASE_ALLOW_RLS_BYPASS=true`, which logs a warning
//! on every start.
//!
//! A test role cannot be given SUPERUSER or BYPASSRLS without a superuser, so the decision is
//! tested on the role attributes; the database check runs against the real (non-superuser) role.

mod common;

use ats_api::app::{self, ApiConfig, PreparedApi, StartupError};
use ats_core::testing::TestDatabase;
use common::CapturedLogs;

#[test]
fn a_role_that_bypasses_row_level_security_is_refused_with_its_reason() {
    for (superuser, bypass, reason) in [
        (true, false, "is a superuser"),
        (false, true, "has BYPASSRLS"),
        (true, true, "is a superuser and has BYPASSRLS"),
    ] {
        let err = app::check_rls_bypass(superuser, bypass, false).unwrap_err();
        assert!(
            matches!(err, StartupError::RlsBypass(r) if r == reason),
            "{err:?}"
        );
        let message = err.to_string();
        assert!(message.contains(reason), "{message}");
        assert!(
            message.contains("DATABASE_ALLOW_RLS_BYPASS=true"),
            "{message}"
        );
    }
    app::check_rls_bypass(false, false, false).expect("a plain role starts");
}

#[test]
fn the_override_starts_anyway_and_warns_on_every_start() {
    let logs = CapturedLogs::default();
    {
        let _guard = logs.install();
        app::check_rls_bypass(true, false, true).expect("the override starts");
        app::check_rls_bypass(true, false, true).expect("the override starts");
        app::check_rls_bypass(false, false, true).expect("the override starts");
    }
    let logs = logs.contents();
    assert_eq!(
        logs.matches("WARN").count(),
        3,
        "one warning per start: {logs}"
    );
    assert!(logs.contains("DATABASE_ALLOW_RLS_BYPASS=true"), "{logs}");
    assert!(logs.contains("reason=\"is a superuser\""), "{logs}");
}

#[test]
fn the_override_is_parsed_strictly() {
    let config = |value: Option<&str>| {
        ApiConfig::from_lookup(|name| match name {
            "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
            "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
            "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
            "SPAM_NETWORK_KEY" => Some(ats_core::testing::TEST_SPAM_NETWORK_KEY.to_owned()),
            "SCHEDULING_LINK_KEY" => Some(ats_core::testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
            "TALENT_SEARCH_CURSOR_KEY" => {
                Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
            }
            "DATABASE_URL" => Some("postgres://u:p@127.0.0.1:9/db".to_owned()),
            "DATABASE_ALLOW_RLS_BYPASS" => value.map(str::to_owned),
            _ => None,
        })
    };
    assert!(!config(None).unwrap().allow_rls_bypass);
    assert!(!config(Some("false")).unwrap().allow_rls_bypass);
    assert!(config(Some("true")).unwrap().allow_rls_bypass);
    assert!(config(Some("yes")).is_err());
}

/// The startup check reads the connected role's attributes: the test role (as in CI) has
/// neither, so the API starts without the override.
#[tokio::test]
async fn the_api_starts_as_a_role_without_superuser_or_bypassrls() {
    let test_db = TestDatabase::create().await;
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
        _ => None,
    })
    .unwrap();
    config.database = test_db.settings();
    assert!(!config.allow_rls_bypass);
    let pool = ats_core::db::connect(&test_db.settings()).await.unwrap();
    common::assert_rls_applies(&pool).await;
    app::check_database_role(&pool, false)
        .await
        .expect("the role is accepted");
    pool.close().await;
    PreparedApi::prepare(&config).await.expect("the API starts");
}
