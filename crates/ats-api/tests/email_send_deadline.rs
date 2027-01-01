//! ADR 0007 §2 step 2: the end-to-end deadline of one invitation email's send comes from
//! `VEYTOR_EMAIL_SEND_DEADLINE_SECS` (default 30 seconds, at least 1).

use std::time::Duration;

use ats_api::app::ApiConfig;

fn config(deadline: Option<&'static str>) -> Result<ApiConfig, ats_core::config::ConfigError> {
    ApiConfig::from_lookup(|name| match name {
        "DATABASE_URL" => Some("postgres://user:secret@localhost/db".to_owned()),
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "SPAM_NETWORK_KEY" => Some(ats_core::testing::TEST_SPAM_NETWORK_KEY.to_owned()),
        "SCHEDULING_LINK_KEY" => Some(ats_core::testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "VEYTOR_EMAIL_SEND_DEADLINE_SECS" => deadline.map(str::to_owned),
        _ => None,
    })
}

#[test]
fn the_send_deadline_defaults_to_thirty_seconds_and_is_configurable() {
    assert_eq!(
        config(None).unwrap().email_send_deadline,
        Duration::from_secs(30)
    );
    assert_eq!(
        config(Some("5")).unwrap().email_send_deadline,
        Duration::from_secs(5)
    );
}

#[test]
fn a_zero_or_unreadable_send_deadline_stops_startup() {
    for bad in ["0", "soon", "-1"] {
        let error = config(Some(bad)).unwrap_err().to_string();
        assert!(error.contains("VEYTOR_EMAIL_SEND_DEADLINE_SECS"), "{error}");
    }
}
