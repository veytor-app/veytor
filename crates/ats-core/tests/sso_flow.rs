//! OIDC flow-cookie derivation and same-origin redirect validation (ATS-001 §9.2.3).

use ats_core::auth::sso::{FlowCookie, RedirectPath};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use proptest::prelude::*;

#[test]
fn the_browser_cookie_is_the_only_input_to_every_flow_value() {
    let cookie = FlowCookie::parse("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8").unwrap();

    assert_eq!(
        cookie.lookup_key(),
        [
            155, 109, 44, 3, 3, 56, 252, 165, 65, 241, 9, 111, 200, 157, 196, 83, 68, 120, 194, 93,
            76, 142, 236, 171, 27, 162, 76, 176, 7, 184, 72, 231
        ]
    );
    assert_eq!(
        cookie.state(),
        "d5_9LJ6wQ08lNjgr1JZAJAJ6z2x0F7U9QUEmSTonNxk"
    );
    assert_eq!(
        cookie.nonce(),
        "oRW6OEnF-FNRh98ghTSrhwXv-5Vu8dEcJVd3k90aeoE"
    );
    assert_eq!(
        cookie.pkce_verifier(),
        "sygfVYLHBThmSTSJUNkfsfgLZwg1rOOgl_2bp-gaxdI"
    );
    assert!(cookie.matches_state(&cookie.state()));
    assert!(!cookie.matches_state(&cookie.nonce()));
}

#[test]
fn redirect_paths_belong_to_the_public_origin() {
    assert_eq!(RedirectPath::parse(None).unwrap().as_str(), "/");
    assert_eq!(
        RedirectPath::parse(Some("/jobs?tab=1#assigned"))
            .unwrap()
            .as_str(),
        "/jobs?tab=1#assigned"
    );
    for path in [
        "//example.com",
        "/\\example.com",
        "https://example.com",
        "/a/../b",
        "/./a",
        "/%2fexample.com",
        "/%5Cexample.com",
        "/a/.%2e/b",
        "/jobs\r\nother",
        &format!("/{}", "a".repeat(2048)),
    ] {
        assert!(RedirectPath::parse(Some(path)).is_err(), "{path:?}");
    }
}

proptest! {
    #[test]
    fn the_cookie_round_trips_without_accepting_a_different_state(
        bytes in proptest::array::uniform32(any::<u8>()),
    ) {
        let encoded = URL_SAFE_NO_PAD.encode(bytes);
        let cookie = FlowCookie::parse(&encoded).unwrap();
        let state = cookie.state();
        let mut other_state = state.clone();
        let different = if state.starts_with('a') { "b" } else { "a" };
        other_state.replace_range(..1, different);
        prop_assert_eq!(cookie.expose(), encoded.as_str());
        prop_assert!(cookie.matches_state(&state));
        prop_assert!(!cookie.matches_state(&other_state));
        prop_assert_eq!(cookie.pkce_verifier().len(), 43);
    }
}
