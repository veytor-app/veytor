use super::*;

/// Spec §9 S2 criterion 2: no signature or token is compared in variable time.
#[test]
fn the_authentication_module_uses_no_equality_operator() {
    let source = include_str!("../whatsapp_signature.rs");
    for operator in ["==", "!="] {
        assert!(!source.contains(operator), "{operator}");
    }
}

#[test]
fn the_token_must_match_exactly() {
    let stored = Secret::new("verify-me".to_owned());
    assert!(verify_token_matches(&stored, "verify-me"));
    for other in ["verify-m", "verify-me ", "VERIFY-ME", ""] {
        assert!(!verify_token_matches(&stored, other), "{other}");
    }
}
