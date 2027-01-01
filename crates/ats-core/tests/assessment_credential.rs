//! The public runner credential (ADR 0013 A1).

use ats_core::assessments::credential::AssessmentLinkKey;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use uuid::Uuid;

#[test]
fn an_issuance_has_one_stable_credential_and_each_field_is_authenticated() {
    let key = AssessmentLinkKey::parse(&URL_SAFE_NO_PAD.encode([7; 32])).unwrap();
    let id = Uuid::from_u128(1234);
    let token = key.issue(id, 2);
    assert_eq!(token, key.issue(id, 2));
    assert_ne!(token, key.issue(id, 3));
    let bytes = URL_SAFE_NO_PAD.decode(&token).unwrap();
    assert_eq!(bytes.len(), 60);
    assert_eq!(&bytes[..16], id.as_bytes());
    assert_eq!(&bytes[16..20], &2_i32.to_be_bytes());
    assert_eq!(&bytes[20..28], &1_i64.to_be_bytes());
    let verified = key.verify(&token).unwrap();
    assert_eq!(verified.submission_id(), id);
    assert_eq!(verified.link_version(), 2);
    for index in 0..bytes.len() {
        let mut changed = bytes.clone();
        changed[index] ^= 1;
        assert!(key.verify(&URL_SAFE_NO_PAD.encode(changed)).is_none());
    }
    let replacement = AssessmentLinkKey::parse(&URL_SAFE_NO_PAD.encode([8; 32])).unwrap();
    assert!(replacement.verify(&token).is_none());
    for malformed in ["", "!", &token[..79], &format!("{token}=")] {
        assert!(key.verify(malformed).is_none());
    }
}

#[test]
fn configuration_requires_exactly_32_unpadded_bytes() {
    for value in [
        String::new(),
        URL_SAFE_NO_PAD.encode([0; 31]),
        URL_SAFE_NO_PAD.encode([0; 33]),
        format!("{}=", URL_SAFE_NO_PAD.encode([0; 32])),
        format!(" {}", URL_SAFE_NO_PAD.encode([0; 32])),
    ] {
        assert!(AssessmentLinkKey::parse(&value).is_err());
    }
}
